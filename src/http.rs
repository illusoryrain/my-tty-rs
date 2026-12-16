//! HTTP 路由、响应辅助、请求体边界与登录接口。
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::response::Response;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::json;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::assets::Assets;
use crate::auth::{self, Auth};
use crate::config::Config;
use crate::terminal::Manager;
use crate::util::{accepts_gzip, path_only, query_param};

pub type Resp = Response;

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub auth: Arc<Auth>,
    pub assets: Arc<Assets>,
    pub manager: Arc<Manager>,
}

#[derive(Debug, Clone, Copy)]
pub enum BodyError {
    Bad,
    TooLarge,
}

pub fn add_security_headers(resp: &mut Resp) {
    let h = resp.headers_mut();
    h.insert(HeaderName::from_static("x-content-type-options"), HeaderValue::from_static("nosniff"));
    h.insert(HeaderName::from_static("referrer-policy"), HeaderValue::from_static("no-referrer"));
    h.insert(HeaderName::from_static("x-frame-options"), HeaderValue::from_static("DENY"));
    h.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static(
            "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; font-src 'self'; connect-src 'self' ws: wss:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
    );
}

pub async fn security_middleware(req: Request<Body>, next: axum::middleware::Next) -> Resp {
    let mut resp = next.run(req).await;
    add_security_headers(&mut resp);
    resp
}

fn with_common(status: StatusCode, content_type: &'static str, body: Body, close: bool) -> Resp {
    let mut builder = Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, content_type)
        .header(axum::http::header::CACHE_CONTROL, "no-store");
    if close {
        builder = builder.header(axum::http::header::CONNECTION, "close");
    }
    let mut resp = builder.body(body).unwrap();
    add_security_headers(&mut resp);
    resp
}

pub fn plain_response(status: StatusCode, body: &str, close: bool) -> Resp {
    with_common(status, "text/plain; charset=utf-8", Body::from(body.to_string()), close)
}

fn json_bytes_response_encoded(status: StatusCode, body: Vec<u8>, gzipped: bool, close: bool) -> Resp {
    let mut builder = Response::builder()
        .status(status)
        .header(axum::http::header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(axum::http::header::CACHE_CONTROL, "no-store");
    if gzipped {
        builder = builder
            .header(axum::http::header::CONTENT_ENCODING, "gzip")
            .header(axum::http::header::VARY, "accept-encoding");
    }
    if close {
        builder = builder.header(axum::http::header::CONNECTION, "close");
    }
    let mut resp = builder.body(Body::from(body)).unwrap();
    add_security_headers(&mut resp);
    resp
}

pub fn json_bytes_response(status: StatusCode, raw: Vec<u8>, allow_gzip: bool, close: bool) -> Resp {
    let mut body = raw;
    let mut gzipped = false;
    if allow_gzip && body.len() >= 1024 {
        if let Ok(z) = crate::util::gzip_compress(&body) {
            if z.len() < body.len() {
                body = z;
                gzipped = true;
            }
        }
    }
    json_bytes_response_encoded(status, body, gzipped, close)
}

pub fn json_response<T: serde::Serialize>(status: StatusCode, value: &T, allow_gzip: bool) -> Resp {
    match serde_json::to_vec(value) {
        Ok(raw) => json_bytes_response(status, raw, allow_gzip, false),
        Err(_) => json_bytes_response_encoded(
            StatusCode::INTERNAL_SERVER_ERROR,
            br#"{"error":"json_encode_failed"}"#.to_vec(),
            false,
            false,
        ),
    }
}

/// 对较大的 JSON 响应在 blocking 线程池中做 gzip，避免阻塞 Tokio 工作线程。
pub async fn json_response_async<T: serde::Serialize + Sync>(
    status: StatusCode,
    value: &T,
    allow_gzip: bool,
) -> Resp {
    let Ok(raw) = serde_json::to_vec(value) else {
        return json_bytes_response_encoded(
            StatusCode::INTERNAL_SERVER_ERROR,
            br#"{"error":"json_encode_failed"}"#.to_vec(),
            false,
            false,
        );
    };
    if !allow_gzip || raw.len() < 1024 {
        return json_bytes_response_encoded(status, raw, false, false);
    }
    match tokio::task::spawn_blocking(move || {
        if let Ok(z) = crate::util::gzip_compress(&raw) {
            if z.len() < raw.len() {
                return (z, true);
            }
        }
        (raw, false)
    })
    .await
    {
        Ok((body, gzipped)) => json_bytes_response_encoded(status, body, gzipped, false),
        Err(_) => json_bytes_response_encoded(
            StatusCode::INTERNAL_SERVER_ERROR,
            br#"{"error":"gzip_failed"}"#.to_vec(),
            false,
            false,
        ),
    }
}

pub fn fail_json(status: StatusCode, code: &str, close: bool) -> Resp {
    let raw = serde_json::to_vec(&json!({"error": code})).unwrap_or_else(|_| b"{\"error\":\"error\"}".to_vec());
    json_bytes_response(status, raw, false, close)
}

pub fn close_error(status: StatusCode, code: &str) -> Resp {
    fail_json(status, code, true)
}

fn close_unread_body_error(resp: &mut Resp, method: &Method, path: &str, has_body: bool) {
    if !has_body
        || *method != Method::PUT
        || !(resp.status().is_client_error() || resp.status().is_server_error())
    {
        return;
    }
    let body_endpoint = matches!(
        path,
        "/api/fs/write" | "/api/fs/upload" | "/api/ssh/fs/write" | "/api/ssh/fs/upload"
    );
    if body_endpoint {
        resp.headers_mut()
            .insert(axum::http::header::CONNECTION, HeaderValue::from_static("close"));
    }
}

pub fn content_length(headers: &HeaderMap) -> Option<u64> {
    let val = headers.get(axum::http::header::CONTENT_LENGTH)?;
    let s = val.to_str().ok()?.trim();
    s.parse::<u64>().ok()
}

pub fn content_length_checked(headers: &HeaderMap) -> Result<Option<u64>, ()> {
    match headers.get(axum::http::header::CONTENT_LENGTH) {
        None => Ok(None),
        Some(val) => {
            let s = val.to_str().map_err(|_| ())?.trim();
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(());
            }
            s.parse::<u64>().map(Some).map_err(|_| ())
        }
    }
}

pub fn declares_body(headers: &HeaderMap) -> Result<bool, ()> {
    let te = headers.contains_key(axum::http::header::TRANSFER_ENCODING);
    let cl = content_length_checked(headers)?;
    Ok(te || cl.is_some())
}

pub async fn read_body_limited_with_timeout(
    body: Body,
    cap: usize,
    timeout: Duration,
) -> Result<Vec<u8>, BodyError> {
    let mut stream = body.into_data_stream();
    let mut out: Vec<u8> = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let next = tokio::time::timeout_at(deadline, stream.next())
            .await
            .map_err(|_| BodyError::Bad)?;
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|_| BodyError::Bad)?;
        if out.len() + chunk.len() > cap {
            return Err(BodyError::TooLarge);
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

pub async fn read_body_limited(body: Body, cap: usize) -> Result<Vec<u8>, BodyError> {
    let secs = 120u64 + (cap as u64 / 32_768);
    let timeout = Duration::from_secs(secs.min(3600));
    read_body_limited_with_timeout(body, cap, timeout).await
}

pub fn upload_deadline(headers: &HeaderMap) -> tokio::time::Instant {
    let bytes = content_length(headers).unwrap_or(64 * 1024 * 1024);
    let secs = (120u64 + bytes / 32_768).min(3600);
    tokio::time::Instant::now() + Duration::from_secs(secs)
}

pub fn peer_is_loopback(peer: IpAddr) -> bool {
    match peer {
        IpAddr::V4(v4) => v4.octets()[0] == 127,
        IpAddr::V6(v6) => v6 == std::net::Ipv6Addr::LOCALHOST,
    }
}

pub fn peer_text(peer: IpAddr) -> String {
    peer.to_string()
}

pub fn is_secure_request(headers: &HeaderMap, trust_forwarded: bool) -> bool {
    if !trust_forwarded {
        return false;
    }
    for val in headers.get_all("x-forwarded-proto").iter() {
        if let Ok(s) = val.to_str() {
            if s.trim().eq_ignore_ascii_case("https") {
                return true;
            }
        }
    }
    false
}

pub fn origin_allowed(headers: &HeaderMap, trust_forwarded: bool) -> bool {
    let origin = match headers.get(axum::http::header::ORIGIN).and_then(|v| v.to_str().ok()) {
        Some(v) => v,
        None => return true,
    };
    let host = headers.get(axum::http::header::HOST).and_then(|v| v.to_str().ok());
    let mut forwarded_host = if trust_forwarded {
        headers.get("x-forwarded-host").and_then(|v| v.to_str().ok())
    } else {
        None
    };
    if !trust_forwarded {
        forwarded_host = None;
    }
    let expected = if let Some(h) = host {
        if let Some(fh) = forwarded_host {
            let first = fh.split(',').next().unwrap_or("").trim();
            if !first.is_empty() {
                first.to_string()
            } else {
                h.to_string()
            }
        } else {
            h.to_string()
        }
    } else if let Some(fh) = forwarded_host {
        fh.trim().to_string()
    } else {
        return false;
    };
    let rest = if let Some(r) = origin.strip_prefix("http://") {
        r
    } else if let Some(r) = origin.strip_prefix("https://") {
        r
    } else {
        return false;
    };
    let trimmed = rest.trim_end_matches('/');
    trimmed.eq_ignore_ascii_case(&expected)
}

fn if_none_match(headers: &HeaderMap, tag: &str) -> bool {
    for val in headers.get_all(axum::http::header::IF_NONE_MATCH).iter() {
        if let Ok(s) = val.to_str() {
            for part in s.split(',') {
                let t = part.trim();
                if t == tag || t == "*" {
                    return true;
                }
            }
        }
    }
    false
}

static AUTH_LOG: OnceLock<Mutex<std::collections::HashMap<IpAddr, Instant>>> = OnceLock::new();

pub fn should_log_auth_failure(peer: IpAddr) -> bool {
    let map = AUTH_LOG.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut guard = map.lock().unwrap();
    let now = Instant::now();
    if let Some(last) = guard.get(&peer) {
        if now.duration_since(*last) < Duration::from_secs(1) {
            return false;
        }
    }
    if guard.len() > 64 {
        guard.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
    }
    guard.insert(peer, now);
    true
}

pub fn accepts_body(path: &str, method: &Method) -> bool {
    match path {
        "/api/auth/login" | "/api/ssh/hosts" | "/api/ssh/test" => method == Method::POST,
        "/api/fs/write" | "/api/fs/upload" | "/api/ssh/fs/write" | "/api/ssh/fs/upload" => method == Method::PUT,
        _ => false,
    }
}

pub async fn fallback(State(state): State<AppState>, req: Request<Body>) -> Resp {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let target = match req.uri().query() {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.clone(),
    };
    let headers = req.headers().clone();
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let trust_forwarded = peer_is_loopback(peer);

    let te = headers.contains_key(axum::http::header::TRANSFER_ENCODING);
    let cl_present = headers.contains_key(axum::http::header::CONTENT_LENGTH);
    if te && cl_present {
        return close_error(StatusCode::BAD_REQUEST, "bad_request");
    }
    let cl = match content_length_checked(&headers) {
        Ok(v) => v,
        Err(_) => return close_error(StatusCode::BAD_REQUEST, "bad_request"),
    };
    let has_body = te || cl.unwrap_or(0) != 0;
    if has_body && !accepts_body(&path, &method) {
        return plain_response(StatusCode::BAD_REQUEST, "{\"error\":\"unexpected_body\"}\n", true);
    }
    if method != Method::GET && method != Method::HEAD && !origin_allowed(&headers, trust_forwarded) {
        return plain_response(StatusCode::FORBIDDEN, "{\"error\":\"bad_origin\"}\n", true);
    }

    if path == "/api/auth/login" {
        if method != Method::POST {
            return plain_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n", true);
        }
        return handle_login(state, req, peer, trust_forwarded).await;
    }

    if path.starts_with("/api/") {
        let cookie = auth::cookie_from_headers(&headers);
        let auth_session = cookie.as_deref().and_then(|c| state.auth.validate_id(c));
        let Some(auth_session) = auth_session else {
            if should_log_auth_failure(peer) {
                eprintln!(
                    "未认证 API path={} peer={} cookie={}",
                    crate::util::log_sanitize(&path),
                    peer_text(peer),
                    if cookie.is_none() { "no" } else { "yes" }
                );
            }
            return fail_json(StatusCode::UNAUTHORIZED, "unauthorized", true);
        };
        if path == "/api/auth/logout" {
            if method != Method::POST {
                return plain_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n", false);
            }
            eprintln!("注销 peer={}", peer_text(peer));
            if let Some(c) = cookie.as_deref() {
                if let Some(session_id) = state.auth.logout(c) {
                    state.manager.revoke_auth_session(session_id);
                }
            }
            let cookie_header = auth::set_cookie_value(
                None,
                0,
                is_secure_request(&headers, trust_forwarded),
            );
            let mut resp = json_bytes_response(StatusCode::OK, b"{\"ok\":true}".to_vec(), false, false);
            if let Ok(v) = HeaderValue::from_str(&cookie_header) {
                resp.headers_mut().insert(axum::http::header::SET_COOKIE, v);
            }
            return resp;
        }
        if path == "/api/auth/status" {
            if method != Method::GET {
                return plain_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n", false);
            }
            return json_response(StatusCode::OK, &json!({"authenticated": true}), false);
        }
        if path == "/api/auth/ticket" {
            if method != Method::POST {
                return plain_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n", false);
            }
            let Some(ticket) = state.auth.issue_ticket(auth_session) else {
                return fail_json(StatusCode::UNAUTHORIZED, "unauthorized", false);
            };
            return json_response(StatusCode::OK, &json!({"ticket": ticket}), false);
        }
        if path.starts_with("/api/ssh/fs/") {
            let mut resp = crate::ssh::routes::handle_fs(state, auth_session, req).await;
            close_unread_body_error(&mut resp, &method, &path, has_body);
            return resp;
        }
        if path == "/api/ssh/hosts" || path == "/api/ssh/test" {
            return crate::ssh::routes::handle_host_settings(state, req).await;
        }
        if path.starts_with("/api/fs/") {
            let mut resp = crate::fs::handle(req).await;
            close_unread_body_error(&mut resp, &method, &path, has_body);
            return resp;
        }
        return fail_json(StatusCode::NOT_FOUND, "not_found", false);
    }

    if method != Method::GET && method != Method::HEAD {
        return plain_response(StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n", false);
    }
    serve_static(&state, &headers, &method, &target)
}

async fn handle_login(state: AppState, req: Request<Body>, peer: IpAddr, trust_forwarded: bool) -> Resp {
    let headers = req.headers().clone();
    let body = req.into_body();
    if let Some(cl) = content_length(&headers) {
        if cl > 4096 {
            return close_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_body");
        }
    }
    let secure = is_secure_request(&headers, trust_forwarded);
    let bytes = match read_body_limited_with_timeout(body, 4096, Duration::from_secs(10)).await {
        Ok(b) => b,
        Err(BodyError::TooLarge) => return close_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_body"),
        Err(BodyError::Bad) => return close_error(StatusCode::BAD_REQUEST, "bad_body"),
    };
    #[derive(Deserialize)]
    struct LoginRequest {
        #[serde(default)]
        password: String,
    }
    let parsed: LoginRequest = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return fail_json(StatusCode::BAD_REQUEST, "bad_body", true),
    };
    let Some(login) = state.auth.login(&parsed.password) else {
        eprintln!("登录失败 peer={}", peer_text(peer));
        return fail_json(StatusCode::UNAUTHORIZED, "invalid_password", false);
    };
    eprintln!("登录成功 peer={}", peer_text(peer));
    let ttl_seconds = state.cfg.session_ttl_days as i64 * 86400;
    let cookie = auth::set_cookie_value(Some(&login.cookie), ttl_seconds, secure);
    let payload = json!({"ok": true, "expires_at": login.expires_at_s});
    let raw = serde_json::to_vec(&payload).unwrap_or_else(|_| b"{\"ok\":true}".to_vec());
    let mut resp = json_bytes_response(StatusCode::OK, raw, false, false);
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(axum::http::header::SET_COOKIE, v);
    }
    resp
}

fn serve_static(state: &AppState, headers: &HeaderMap, method: &Method, target: &str) -> Resp {
    let path = path_only(target);
    if path == "/favicon.ico" {
        let mut resp = Response::builder().status(StatusCode::NO_CONTENT).body(Body::empty()).unwrap();
        add_security_headers(&mut resp);
        return resp;
    }
    let Some(asset) = state.assets.get(path) else {
        return plain_response(StatusCode::NOT_FOUND, "not found\n", false);
    };
    let use_gzip = asset.gzip.is_some() && accepts_gzip(headers);
    let tag = state.assets.etag(use_gzip);
    let requested_v = query_param(target, "v").ok().flatten();
    let cache_control = if asset.version_matches(requested_v.as_deref()) {
        crate::assets::IMMUTABLE_CACHE_CONTROL
    } else {
        asset.cache_control
    };
    if if_none_match(headers, tag) {
        let mut resp = Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(axum::http::header::CACHE_CONTROL, cache_control)
            .header(axum::http::header::ETAG, tag)
            .header(axum::http::header::VARY, "accept-encoding")
            .body(Body::empty())
            .unwrap();
        add_security_headers(&mut resp);
        return resp;
    }
    let data: bytes::Bytes = if use_gzip {
        asset.gzip.clone().unwrap_or_else(|| asset.body.clone())
    } else {
        asset.body.clone()
    };
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, asset.mime)
        .header(axum::http::header::CACHE_CONTROL, cache_control)
        .header(axum::http::header::ETAG, tag)
        .header(axum::http::header::VARY, "accept-encoding");
    if use_gzip {
        builder = builder.header(axum::http::header::CONTENT_ENCODING, "gzip");
    }
    builder = builder.header(axum::http::header::CONTENT_LENGTH, data.len().to_string());
    let body = if *method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(data)
    };
    let mut resp = builder.body(body).unwrap();
    add_security_headers(&mut resp);
    resp
}

