//! SSH 主机配置、连接测试与远程 SFTP 文件 API。
use super::client::{self, ProbeResult};
use super::config::{self, AddError};
use crate::fs::path as fspath;
use crate::fs::{FsError, MAX_LIST_ENTRIES, MAX_READ, MAX_UPLOAD, MAX_WRITE};
use crate::http::{self, AppState};
use crate::http::{close_error, fail_json, json_response, json_response_async, read_body_limited, BodyError};
use crate::terminal::Session;
use crate::util::{accepts_gzip, content_version, parse_hex_16, query_param, query_param_raw};
use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use futures_util::StreamExt;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn target_string(req: &Request<Body>) -> String {
    match req.uri().query() {
        Some(q) if !q.is_empty() => format!("{}?{}", req.uri().path(), q),
        _ => req.uri().path().to_string(),
    }
}

pub async fn handle_host_settings(state: AppState, req: Request<Body>) -> Response {
    let path = req.uri().path().to_string();
    if path == "/api/ssh/hosts" {
        return handle_hosts(req).await;
    }
    if path == "/api/ssh/test" {
        let _ = state;
        return handle_test(req).await;
    }
    fail_json(StatusCode::NOT_FOUND, "not_found", false)
}

async fn handle_hosts(req: Request<Body>) -> Response {
    let method = req.method().clone();
    let target = target_string(&req);
    let headers = req.headers().clone();
    let gz = accepts_gzip(&headers);
    if method == Method::GET || method == Method::HEAD {
        let path = config::config_path().to_string_lossy().to_string();
        let rel = path.strip_prefix('/').unwrap_or(&path).to_string();
        let hosts = match config::list_hosts() {
            Ok(h) => h,
            Err(_) => return fail_json(StatusCode::INTERNAL_SERVER_ERROR, "ssh_config", false),
        };
        return json_response(StatusCode::OK, &json!({"path": rel, "hosts": hosts}), gz);
    }
    if method == Method::DELETE {
        let name = match query_param(&target, "name") {
            Ok(Some(n)) => n,
            Ok(None) => return fail_json(StatusCode::BAD_REQUEST, "missing_name", false),
            Err(_) => return fail_json(StatusCode::BAD_REQUEST, "bad_query", false),
        };
        if name.is_empty() {
            return fail_json(StatusCode::BAD_REQUEST, "missing_name", false);
        }
        return match config::remove_host(&name) {
            Ok(()) => json_response(StatusCode::OK, &json!({"ok": true}), gz),
            Err(AddError::HostNotFound) => fail_json(StatusCode::NOT_FOUND, "ssh_config", false),
            Err(_) => fail_json(StatusCode::INTERNAL_SERVER_ERROR, "ssh_config", false),
        };
    }
    if method != Method::POST {
        return fail_json(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", false);
    }
    if let Some(cl) = http::content_length(&headers) {
        if cl > 4096 {
            return fail_json(StatusCode::PAYLOAD_TOO_LARGE, "bad_body", true);
        }
    }
    let body = req.into_body();
    let bytes = match read_body_limited(body, 4096).await {
        Ok(b) => b,
        Err(BodyError::TooLarge) => return close_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_body"),
        Err(BodyError::Bad) => return fail_json(StatusCode::BAD_REQUEST, "bad_body", true),
    };
    #[derive(Deserialize)]
    struct AddHostRequest {
        #[serde(default)]
        command: String,
    }
    let parsed: AddHostRequest = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return fail_json(StatusCode::BAD_REQUEST, "bad_body", false),
    };
    let spec = match config::parse_add_command(&parsed.command) {
        Ok(s) => s,
        Err(_) => return fail_json(StatusCode::BAD_REQUEST, "invalid_command", false),
    };
    match config::append_host(&spec) {
        Ok(()) => json_response(StatusCode::OK, &json!({"alias": spec.host}), gz),
        Err(AddError::HostExists) => fail_json(StatusCode::CONFLICT, "ssh_config", false),
        Err(AddError::InvalidCommand) => fail_json(StatusCode::BAD_REQUEST, "ssh_config", false),
        Err(_) => fail_json(StatusCode::INTERNAL_SERVER_ERROR, "ssh_config", false),
    }
}

async fn handle_test(req: Request<Body>) -> Response {
    let method = req.method().clone();
    if method != Method::POST {
        return fail_json(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", false);
    }
    let headers = req.headers().clone();
    if let Some(cl) = http::content_length(&headers) {
        if cl > 8192 {
            return fail_json(StatusCode::PAYLOAD_TOO_LARGE, "bad_body", true);
        }
    }
    let body = req.into_body();
    let bytes = match read_body_limited(body, 8192).await {
        Ok(b) => b,
        Err(BodyError::TooLarge) => return close_error(StatusCode::PAYLOAD_TOO_LARGE, "bad_body"),
        Err(BodyError::Bad) => return fail_json(StatusCode::BAD_REQUEST, "bad_body", true),
    };
    #[derive(Deserialize)]
    struct TestRequest {
        #[serde(default)]
        host: String,
        #[serde(default)]
        password: String,
    }
    let parsed: TestRequest = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(_) => return fail_json(StatusCode::BAD_REQUEST, "bad_body", false),
    };
    if parsed.host.is_empty() {
        return json_response(StatusCode::BAD_REQUEST, &json!({"ok": false, "error": "主机不能为空"}), false);
    }
    let password = if parsed.password.is_empty() { None } else { Some(parsed.password.as_str()) };
    let result = client::probe(&parsed.host, password).await;
    let payload = match result {
        ProbeResult::Ok => json!({"ok": true}),
        ProbeResult::UnknownHostKey => json!({"ok": false, "reason": "unknown_host_key", "error": "主机密钥尚未确认；点击“连接”后会显示指纹，由你确认。"}),
        ProbeResult::ChangedHostKey => json!({"ok": false, "reason": "changed_host_key", "error": "主机密钥已变化；点击“连接”后会显示警告，确认后才能继续。"}),
        ProbeResult::RevokedHostKey => json!({"ok": false, "reason": "revoked_host_key", "error": "主机密钥已被 known_hosts 标记为 @revoked，连接被拒绝。"}),
        ProbeResult::AuthPromptRequired => json!({"ok": false, "reason": "auth_prompt_required", "error": "私钥已加密；点击“连接”后会提示输入口令。"}),
        ProbeResult::AuthInteractiveRequired => json!({"ok": false, "reason": "auth_interactive_required", "error": "服务器需要交互式认证（OTP/二次验证）；点击“连接”后按提示输入。"}),
        ProbeResult::AuthOkExecFailed => json!({"ok": false, "reason": "auth_ok_exec_failed", "error": "认证成功，但服务器拒绝执行测试命令；点击“连接”继续，终端可能仍可用。"}),
        ProbeResult::ProxyJumpUntested => json!({"ok": false, "reason": "proxy_jump_untested", "error": "该主机配置了 ProxyJump；点击“连接”由实际连接流程测试跳板和认证。"}),
        ProbeResult::AuthFailed { user, host, methods } => {
            let message = if methods.is_empty() {
                format!("认证失败：{user}@{host}（服务器没有接受密码或密钥）")
            } else {
                format!("认证失败：{user}@{host} 未通过（服务器允许：{methods}）")
            };
            json!({"ok": false, "reason": "auth_failed", "error": message})
        }
        ProbeResult::Failed(message) => json!({"ok": false, "error": message}),
    };
    json_response(StatusCode::OK, &payload, false)
}

fn qraw(target: &str, key: &str) -> Result<Option<Vec<u8>>, FsError> {
    query_param_raw(target, key).map_err(|_| FsError::InvalidQuery)
}

fn qpath(target: &str, key: &str) -> Result<String, FsError> {
    let raw = qraw(target, key)?.unwrap_or_default();
    fspath::normalize(&raw)
}

fn qtext(target: &str, key: &str, default: &str) -> Result<String, FsError> {
    match qraw(target, key)? {
        None => Ok(default.to_string()),
        Some(b) => String::from_utf8(b).map_err(|_| FsError::InvalidPath),
    }
}

fn absolutize(rel: &str) -> String {
    if rel.is_empty() {
        "/".to_string()
    } else {
        format!("/{rel}")
    }
}

fn fs_err(e: FsError) -> Response {
    fail_json(e.status(), e.code(), e.close_connection())
}

fn sftp_err(e: russh_sftp::client::error::Error) -> Response {
    use russh_sftp::protocol::StatusCode as SC;
    let status = match &e {
        russh_sftp::client::error::Error::Status(st) => match st.status_code {
            SC::NoSuchFile => StatusCode::NOT_FOUND,
            SC::PermissionDenied => StatusCode::FORBIDDEN,
            _ => StatusCode::BAD_GATEWAY,
        },
        _ => StatusCode::BAD_GATEWAY,
    };
    fail_json(status, "remote_error", false)
}

fn parse_conn(target: &str) -> Option<[u8; 16]> {
    let s = query_param(target, "conn").ok().flatten()?;
    parse_hex_16(&s)
}

fn open_remote(state: &AppState, auth_session: [u8; 16], target: &str) -> Result<(Arc<Session>, Arc<client::RemoteConn>), Response> {
    let conn_id = parse_conn(target).ok_or_else(|| fail_json(StatusCode::NOT_FOUND, "no_remote_session", false))?;
    let session = state
        .manager
        .get_remote(&conn_id, &auth_session)
        .ok_or_else(|| fail_json(StatusCode::NOT_FOUND, "no_remote_session", false))?;
    let remote = session
        .remote
        .clone()
        .ok_or_else(|| fail_json(StatusCode::NOT_FOUND, "no_remote_session", false))?;
    Ok((session, remote))
}

async fn delete_quietly(sftp: &SftpSession, path: &str) {
    let _ = sftp.remove_file(path).await;
}

pub async fn handle_fs(state: AppState, auth_session: [u8; 16], req: Request<Body>) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let target = target_string(&req);
    let headers = req.headers().clone();
    let gz = accepts_gzip(&headers);

    macro_rules! method_ok {
        ($m:expr) => {
            if method != $m {
                return fail_json(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed", false);
            }
        };
    }

    if path == "/api/ssh/fs/list" {
        method_ok!(Method::GET);
        return handle_list(&state, auth_session, &target, gz).await;
    }
    if path == "/api/ssh/fs/read" {
        method_ok!(Method::GET);
        return handle_read(&state, auth_session, &target, gz).await;
    }
    if path == "/api/ssh/fs/write" {
        method_ok!(Method::PUT);
        return handle_write(&state, auth_session, &target, &headers, req.into_body(), gz).await;
    }
    if path == "/api/ssh/fs/mkdir" {
        method_ok!(Method::POST);
        return handle_mkdir(&state, auth_session, &target, gz).await;
    }
    if path == "/api/ssh/fs/chmod" {
        method_ok!(Method::POST);
        return handle_chmod(&state, auth_session, &target, gz).await;
    }
    if path == "/api/ssh/fs/rename" {
        method_ok!(Method::POST);
        return handle_rename(&state, auth_session, &target, gz).await;
    }
    if path == "/api/ssh/fs/delete" {
        method_ok!(Method::DELETE);
        return handle_delete(&state, auth_session, &target, gz).await;
    }
    if path == "/api/ssh/fs/upload" {
        method_ok!(Method::PUT);
        return handle_upload(&state, auth_session, &target, &headers, req.into_body()).await;
    }
    if path == "/api/ssh/fs/download" {
        method_ok!(Method::GET);
        return handle_download(&state, auth_session, &target, &headers).await;
    }
    fail_json(StatusCode::NOT_FOUND, "not_found", false)
}

async fn handle_list(state: &AppState, auth_session: [u8; 16], target: &str, gz: bool) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    let abs = absolutize(&rel);
    struct Entry { name: String, kind: &'static str, size: u64 }
    let mut raw_files: Vec<(String, FileAttributes)> = Vec::new();
    let mut truncated = false;
    {
        let raw_guard = remote.raw_sftp.lock().await;
        if let Some(raw) = raw_guard.as_ref() {
            let handle = match raw.opendir(abs.as_str()).await {
                Ok(h) => h,
                Err(e) => return sftp_err(e),
            };
            loop {
                match raw.readdir(handle.handle.clone()).await {
                    Ok(name) => {
                        for f in name.files {
                            if f.filename == "." || f.filename == ".." {
                                continue;
                            }
                            if raw_files.len() >= MAX_LIST_ENTRIES {
                                truncated = true;
                                break;
                            }
                            raw_files.push((f.filename, f.attrs));
                        }
                        if truncated {
                            break;
                        }
                    }
                    Err(russh_sftp::client::error::Error::Status(st))
                        if st.status_code == russh_sftp::protocol::StatusCode::Eof =>
                    {
                        break;
                    }
                    Err(e) => {
                        let _ = raw.close(handle.handle.clone()).await;
                        return sftp_err(e);
                    }
                }
            }
            let _ = raw.close(handle.handle.clone()).await;
        } else {
            drop(raw_guard);
            let sftp = remote.sftp.lock().await;
            let rd = match sftp.read_dir(abs.as_str()).await {
                Ok(r) => r,
                Err(e) => return sftp_err(e),
            };
            for entry in rd {
                if raw_files.len() >= MAX_LIST_ENTRIES {
                    truncated = true;
                    break;
                }
                let name = entry.file_name();
                if name.is_empty() {
                    truncated = true;
                    continue;
                }
                raw_files.push((name, entry.metadata()));
            }
        }
    }
    let sftp = remote.sftp.lock().await;
    let mut entries: Vec<Entry> = Vec::new();
    for (name, meta) in raw_files {
        if name.is_empty() {
            truncated = true;
            continue;
        }
        let mut kind = crate::fs::kind_from_remote(meta.file_type());
        let mut size = if kind == "file" { meta.len() } else { 0 };
        if kind == "sym_link" {
            let p = fspath::remote_join_abs(&abs, &name);
            if let Ok(st) = sftp.metadata(p.as_str()).await {
                kind = crate::fs::kind_from_remote(st.file_type());
                size = if kind == "file" { st.len() } else { 0 };
            }
        }
        entries.push(Entry { name, kind, size });
    }
    entries.sort_by(|a, b| {
        let ad = a.kind == "directory";
        let bd = b.kind == "directory";
        if ad != bd {
            return if ad { std::cmp::Ordering::Less } else { std::cmp::Ordering::Greater };
        }
        a.name.as_bytes().cmp(b.name.as_bytes())
    });
    let arr: Vec<_> = entries.into_iter().map(|e| json!({"name": e.name, "kind": e.kind, "size": e.size})).collect();
    json_response_async(StatusCode::OK, &json!({"path": rel, "entries": arr, "truncated": truncated}), gz).await
}

async fn handle_read(state: &AppState, auth_session: [u8; 16], target: &str, gz: bool) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    let abs = absolutize(&rel);
    let sftp = remote.sftp.lock().await;
    let meta = match sftp.metadata(abs.as_str()).await {
        Ok(m) => m,
        Err(e) => return sftp_err(e),
    };
    if !meta.file_type().is_file() {
        return fail_json(StatusCode::BAD_REQUEST, "not_a_file", false);
    }
    if meta.len() > MAX_READ as u64 {
        return fail_json(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large", false);
    }
    let bytes = match sftp.read(abs.as_str()).await {
        Ok(b) => b,
        Err(e) => return sftp_err(e),
    };
    if bytes.len() > MAX_READ {
        return fail_json(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large", false);
    }
    if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
        return fail_json(StatusCode::UNSUPPORTED_MEDIA_TYPE, "binary_file", false);
    }
    let version = content_version(&bytes);
    let content = String::from_utf8_lossy(&bytes).into_owned();
    json_response_async(
        StatusCode::OK,
        &json!({"path": rel, "content": content, "size": meta.len(), "version": version}),
        gz,
    )
    .await
}

async fn handle_write(
    state: &AppState,
    auth_session: [u8; 16],
    target: &str,
    headers: &HeaderMap,
    body: Body,
    gz: bool,
) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    let base = match qraw(target, "base") {
        Ok(v) => v.unwrap_or_default(),
        Err(e) => return fs_err(e),
    };
    let exclusive = match qtext(target, "exclusive", "0") {
        Ok(v) => v == "1",
        Err(e) => return fs_err(e),
    };
    let abs = absolutize(&rel);
    if !matches!(http::declares_body(headers), Ok(true)) {
        return fs_err(FsError::LengthRequired);
    }
    if let Some(cl) = http::content_length(headers) {
        if cl > MAX_WRITE as u64 {
            return close_error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large");
        }
    }
    let body_bytes = match read_body_limited(body, MAX_WRITE).await {
        Ok(b) => b,
        Err(BodyError::TooLarge) => return close_error(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large"),
        Err(BodyError::Bad) => return close_error(StatusCode::BAD_REQUEST, "bad_body"),
    };
    let sftp = remote.sftp.lock().await;
    if exclusive {
        match sftp.metadata(abs.as_str()).await {
            Ok(_) => return fail_json(StatusCode::CONFLICT, "already_exists", false),
            Err(e) => {
                use russh_sftp::client::error::Error as SErr;
                use russh_sftp::protocol::StatusCode as SC;
                match &e {
                    SErr::Status(st) if st.status_code == SC::NoSuchFile => {}
                    _ => return sftp_err(e),
                }
            }
        }
    }
    if !base.is_empty() && !exclusive {
        let cur = match sftp.read(abs.as_str()).await {
            Ok(c) => c,
            Err(_) => return fail_json(StatusCode::CONFLICT, "modified_on_disk", false),
        };
        if content_version(&cur).as_bytes() != base.as_slice() {
            return fail_json(StatusCode::CONFLICT, "modified_on_disk", false);
        }
    }
    // temp path helper without dummy
    let dir = match abs.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &abs[..i],
    };
    let rand_hex = crate::util::hex_lower(&crate::util::random_bytes::<8>());
    let tmp = if dir == "/" { format!("/.my-tty-tmp-{rand_hex}") } else { format!("{dir}/.my-tty-tmp-{rand_hex}") };
    let write_result: Result<(), Response> = async {
        if exclusive {
            let mut file = sftp
                .open_with_flags(abs.as_str(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE)
                .await
                .map_err(sftp_err)?;
            if file.write_all(&body_bytes).await.is_err() {
                let _ = file.close().await;
                return Err(fail_json(StatusCode::BAD_GATEWAY, "remote_error", false));
            }
            file.close().await.map_err(|_| fail_json(StatusCode::BAD_GATEWAY, "remote_error", false))?;
            Ok(())
        } else {
            let mut file = sftp
                .open_with_flags(tmp.as_str(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE)
                .await
                .map_err(sftp_err)?;
            if file.write_all(&body_bytes).await.is_err() {
                let _ = file.close().await;
                return Err(fail_json(StatusCode::BAD_GATEWAY, "remote_error", false));
            }
            file.close().await.map_err(|_| fail_json(StatusCode::BAD_GATEWAY, "remote_error", false))?;
            match sftp.posix_rename(tmp.as_str(), abs.as_str()).await {
                Ok(true) => Ok(()),
                Ok(false) => sftp.rename(tmp.as_str(), abs.as_str()).await.map_err(sftp_err),
                Err(e) => Err(sftp_err(e)),
            }
        }
    }
    .await;
    if write_result.is_err() && !exclusive {
        delete_quietly(&sftp, &tmp).await;
    }
    if let Err(r) = write_result {
        return r;
    }
    let version = content_version(&body_bytes);
    json_response(
        StatusCode::OK,
        &json!({"ok": true, "path": rel, "size": body_bytes.len(), "version": version}),
        gz,
    )
}

async fn handle_mkdir(state: &AppState, auth_session: [u8; 16], target: &str, gz: bool) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    let abs = absolutize(&rel);
    let sftp = remote.sftp.lock().await;
    if let Err(e) = sftp.create_dir(abs.as_str()).await {
        return sftp_err(e);
    }
    json_response(StatusCode::OK, &json!({"ok": true, "path": rel}), gz)
}

async fn handle_chmod(state: &AppState, auth_session: [u8; 16], target: &str, gz: bool) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    let mode_text = match qtext(target, "mode", "") {
        Ok(v) => v,
        Err(e) => return fs_err(e),
    };
    let Ok(mode) = u32::from_str_radix(&mode_text, 8) else {
        return fail_json(StatusCode::BAD_REQUEST, "invalid_mode", false);
    };
    let abs = absolutize(&rel);
    let sftp = remote.sftp.lock().await;
    let attrs = FileAttributes { permissions: Some(mode), ..Default::default() };
    if let Err(e) = sftp.set_metadata(abs.as_str(), attrs).await {
        return sftp_err(e);
    }
    json_response(StatusCode::OK, &json!({"ok": true, "path": rel}), gz)
}

async fn handle_rename(state: &AppState, auth_session: [u8; 16], target: &str, gz: bool) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let from_rel = match qpath(target, "from") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    let to_rel = match qpath(target, "to") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if from_rel.is_empty() || to_rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    let from = absolutize(&from_rel);
    let to = absolutize(&to_rel);
    let sftp = remote.sftp.lock().await;
    match sftp.posix_rename(from.as_str(), to.as_str()).await {
        Ok(true) => {}
        Ok(false) => {
            if let Err(e) = sftp.rename(from.as_str(), to.as_str()).await {
                return sftp_err(e);
            }
        }
        Err(e) => return sftp_err(e),
    }
    json_response(StatusCode::OK, &json!({"ok": true, "path": to_rel}), gz)
}

async fn remote_remove_tree(sftp: &SftpSession, abs: &str, is_dir: bool) -> Result<(), Response> {
    if !is_dir {
        return sftp.remove_file(abs).await.map_err(sftp_err);
    }
    let rd = sftp.read_dir(abs).await.map_err(sftp_err)?;
    let mut children = Vec::new();
    for ent in rd {
        let name = ent.file_name();
        children.push((name, ent.metadata().file_type().is_dir()));
    }
    for (name, child_dir) in children {
        let child = fspath::remote_join_abs(abs, &name);
        Box::pin(remote_remove_tree(sftp, &child, child_dir)).await?;
    }
    sftp.remove_dir(abs).await.map_err(sftp_err)
}

async fn handle_delete(state: &AppState, auth_session: [u8; 16], target: &str, gz: bool) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    let abs = absolutize(&rel);
    let sftp = remote.sftp.lock().await;
    let meta = match sftp.symlink_metadata(abs.as_str()).await {
        Ok(m) => m,
        Err(e) => return sftp_err(e),
    };
    let is_dir = meta.file_type().is_dir();
    if let Err(r) = remote_remove_tree(&sftp, &abs, is_dir).await {
        return r;
    }
    json_response(StatusCode::OK, &json!({"ok": true, "path": rel}), gz)
}

async fn handle_upload(
    state: &AppState,
    auth_session: [u8; 16],
    target: &str,
    headers: &HeaderMap,
    body: Body,
) -> Response {
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    if !matches!(http::declares_body(headers), Ok(true)) {
        return fs_err(FsError::LengthRequired);
    }
    if let Some(cl) = http::content_length(headers) {
        if cl > MAX_UPLOAD as u64 {
            return close_error(StatusCode::PAYLOAD_TOO_LARGE, "upload_too_large");
        }
    }
    let abs = absolutize(&rel);
    let dir = match abs.rfind('/') {
        Some(0) | None => "/",
        Some(i) => &abs[..i],
    };
    let rand_hex = crate::util::hex_lower(&crate::util::random_bytes::<8>());
    let tmp = if dir == "/" { format!("/.my-tty-tmp-{rand_hex}") } else { format!("{dir}/.my-tty-tmp-{rand_hex}") };
    let mut file = {
        let sftp = remote.sftp.lock().await;
        match sftp
            .open_with_flags(tmp.as_str(), OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::TRUNCATE)
            .await
        {
            Ok(f) => f,
            Err(e) => return sftp_err(e),
        }
    };
    let mut stream = body.into_data_stream();
    let mut total: u64 = 0;
    let mut failure: Option<(StatusCode, &'static str, bool)> = None;
    let deadline = http::upload_deadline(headers);
    loop {
        let next = match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(v) => v,
            Err(_) => {
                failure = Some((StatusCode::BAD_REQUEST, "bad_body", true));
                break;
            }
        };
        let Some(chunk) = next else { break };
        let chunk = match chunk {
            Ok(c) => c,
            Err(_) => {
                failure = Some((StatusCode::BAD_REQUEST, "bad_body", true));
                break;
            }
        };
        total += chunk.len() as u64;
        if total > MAX_UPLOAD as u64 {
            failure = Some((StatusCode::PAYLOAD_TOO_LARGE, "upload_too_large", true));
            break;
        }
        if file.write_all(&chunk).await.is_err() {
            failure = Some((StatusCode::BAD_GATEWAY, "remote_error", false));
            break;
        }
    }
    let close_ok = file.close().await.is_ok();
    let sftp = remote.sftp.lock().await;
    if let Some((status, code, close)) = failure {
        delete_quietly(&sftp, &tmp).await;
        return if close {
            close_error(status, code)
        } else {
            fail_json(status, code, false)
        };
    }
    if !close_ok {
        delete_quietly(&sftp, &tmp).await;
        return fail_json(StatusCode::BAD_GATEWAY, "remote_error", false);
    }
    let rename_res = match sftp.posix_rename(tmp.as_str(), abs.as_str()).await {
        Ok(true) => Ok(()),
        Ok(false) => sftp.rename(tmp.as_str(), abs.as_str()).await.map_err(sftp_err),
        Err(e) => Err(sftp_err(e)),
    };
    if let Err(r) = rename_res {
        delete_quietly(&sftp, &tmp).await;
        return r;
    }
    json_response(StatusCode::OK, &json!({"ok": true, "path": rel, "size": total}), false)
}

async fn handle_download(state: &AppState, auth_session: [u8; 16], target: &str, headers: &HeaderMap) -> Response {
    let _ = headers;
    let (_session, remote) = match open_remote(state, auth_session, target) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rel = match qpath(target, "path") {
        Ok(p) => p,
        Err(e) => return fs_err(e),
    };
    if rel.is_empty() {
        return fs_err(FsError::InvalidPath);
    }
    let abs = absolutize(&rel);
    let sftp = remote.sftp.lock().await;
    let meta = match sftp.metadata(abs.as_str()).await {
        Ok(m) => m,
        Err(e) => return sftp_err(e),
    };
    if !meta.file_type().is_file() {
        return fail_json(StatusCode::BAD_REQUEST, "not_a_file", false);
    }
    if meta.len() > MAX_UPLOAD as u64 {
        return fail_json(StatusCode::PAYLOAD_TOO_LARGE, "file_too_large", false);
    }
    let mut file = match sftp.open(abs.as_str()).await {
        Ok(f) => f,
        Err(e) => return sftp_err(e),
    };
    drop(sftp);
    let size = meta.len();
    let name = fspath::basename(&rel);
    let disposition = fspath::content_disposition(&name);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            match file.read(&mut buf).await {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(Ok(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = tx.send(Err(std::io::Error::new(std::io::ErrorKind::Other, "read failed"))).await;
                    break;
                }
            }
        }
        let _ = file.close().await;
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    let body = Body::from_stream(stream);
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "application/octet-stream")
        .header(axum::http::header::CONTENT_DISPOSITION, disposition)
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .header(axum::http::header::CONTENT_LENGTH, size.to_string())
        .body(body)
        .unwrap();
    http::add_security_headers(&mut resp);
    resp
}
