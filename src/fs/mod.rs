//! 本地文件 API：路径校验、列表、读写、上传下载、归档。
pub mod archive;
pub mod metadata;
pub mod path;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use futures_util::StreamExt;
use tokio::io::AsyncReadExt;
use serde_json::json;
use std::fs as stdfs;
use std::path::Path;

use crate::http::{fail_json, json_response, json_response_async, Resp};
use crate::util::{accepts_gzip, query_param_raw};
use path::*;

pub const MAX_READ: usize = 1024 * 1024;
pub const MAX_WRITE: usize = 1024 * 1024;
pub const MAX_UPLOAD: usize = 64 * 1024 * 1024;
pub const MAX_LIST_ENTRIES: usize = 10_000;

#[derive(Debug)]
pub enum FsError {
    InvalidPath,
    InvalidQuery,
    NotFound,
    AccessDenied,
    NameTooLong,
    AlreadyExists,
    NotEmpty,
    CrossDevice,
    NotDir,
    #[cfg_attr(windows, allow(dead_code))]
    IsDir,
    MetadataUnsafe,
    FileTooLarge,
    BinaryFile,
    NotAFile,
    BodyTooLarge,
    UploadTooLarge,
    LengthRequired,
    BadBody,
    ModifiedOnDisk,
    MethodNotAllowed,
    Io,
}

impl FsError {
    pub fn status(&self) -> StatusCode {
        match self {
            FsError::InvalidPath
            | FsError::InvalidQuery
            | FsError::NameTooLong
            | FsError::NotAFile
            | FsError::LengthRequired
            | FsError::BadBody => StatusCode::BAD_REQUEST,
            FsError::NotFound => StatusCode::NOT_FOUND,
            FsError::AccessDenied => StatusCode::FORBIDDEN,
            FsError::AlreadyExists
            | FsError::NotEmpty
            | FsError::CrossDevice
            | FsError::NotDir
            | FsError::IsDir
            | FsError::MetadataUnsafe
            | FsError::ModifiedOnDisk => StatusCode::CONFLICT,
            FsError::FileTooLarge | FsError::BodyTooLarge | FsError::UploadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            FsError::BinaryFile => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            FsError::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            FsError::Io => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            FsError::InvalidPath => "invalid_path",
            FsError::InvalidQuery => "invalid_query",
            FsError::NotFound => "not_found",
            FsError::AccessDenied => "access_denied",
            FsError::NameTooLong => "path_too_long",
            FsError::AlreadyExists => "already_exists",
            FsError::NotEmpty => "not_empty",
            FsError::CrossDevice => "cross_device",
            FsError::NotDir => "not_a_directory",
            FsError::IsDir => "is_a_directory",
            FsError::MetadataUnsafe => "metadata_unsafe",
            FsError::FileTooLarge => "file_too_large",
            FsError::BinaryFile => "binary_file",
            FsError::NotAFile => "not_a_file",
            FsError::BodyTooLarge => "body_too_large",
            FsError::UploadTooLarge => "upload_too_large",
            FsError::LengthRequired => "length_required",
            FsError::BadBody => "bad_body",
            FsError::ModifiedOnDisk => "modified_on_disk",
            FsError::MethodNotAllowed => "method_not_allowed",
            FsError::Io => "io_error",
        }
    }

    pub fn close_connection(&self) -> bool {
        matches!(self, FsError::BodyTooLarge | FsError::UploadTooLarge | FsError::BadBody)
    }
}

pub fn map_io(e: std::io::Error) -> FsError {
    #[cfg(unix)]
    {
        return match e.raw_os_error() {
            Some(libc::ENOENT) => FsError::NotFound,
            Some(libc::EEXIST) => FsError::AlreadyExists,
            Some(libc::ENOTEMPTY) => FsError::NotEmpty,
            Some(libc::EXDEV) => FsError::CrossDevice,
            Some(libc::ENOTDIR) => FsError::NotDir,
            Some(libc::EISDIR) => FsError::IsDir,
            Some(libc::EACCES) | Some(libc::EPERM) => FsError::AccessDenied,
            Some(libc::ENAMETOOLONG) => FsError::NameTooLong,
            Some(libc::ELOOP) | Some(libc::EINVAL) => FsError::InvalidPath,
            _ => FsError::Io,
        };
    }
    #[cfg(windows)]
    {
        if let Some(code) = e.raw_os_error() {
            match code {
                2 | 3 => return FsError::NotFound,          // FILE_NOT_FOUND / PATH_NOT_FOUND
                5 => return FsError::AccessDenied,           // ACCESS_DENIED
                80 | 183 => return FsError::AlreadyExists,   // FILE_EXISTS / ALREADY_EXISTS
                145 => return FsError::NotEmpty,             // DIR_NOT_EMPTY
                17 => return FsError::CrossDevice,           // NOT_SAME_DEVICE
                267 => return FsError::NotDir,               // DIR_NAME_INVALID/not a directory
                206 => return FsError::NameTooLong,          // FILENAME_EXCED_RANGE
                _ => {}
            }
        }
        return match e.kind() {
            std::io::ErrorKind::NotFound => FsError::NotFound,
            std::io::ErrorKind::AlreadyExists => FsError::AlreadyExists,
            std::io::ErrorKind::PermissionDenied => FsError::AccessDenied,
            _ => FsError::Io,
        };
    }
    #[allow(unreachable_code)]
    FsError::Io
}

impl From<std::io::Error> for FsError {
    fn from(e: std::io::Error) -> Self {
        map_io(e)
    }
}

fn qparam(target: &str, key: &str) -> Result<Option<Vec<u8>>, FsError> {
    query_param_raw(target, key).map_err(|_| FsError::InvalidQuery)
}

fn qpath(target: &str, key: &str) -> Result<String, FsError> {
    let raw = qparam(target, key)?.unwrap_or_default();
    normalize(&raw)
}

fn qtext(target: &str, key: &str, default: &str) -> Result<String, FsError> {
    match qparam(target, key)? {
        None => Ok(default.to_string()),
        Some(b) => String::from_utf8(b).map_err(|_| FsError::InvalidPath),
    }
}

pub fn target_string(req: &Request<Body>) -> String {
    match req.uri().query() {
        Some(q) if !q.is_empty() => format!("{}?{}", req.uri().path(), q),
        _ => req.uri().path().to_string(),
    }
}

pub async fn handle(req: Request<Body>) -> Resp {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let target = target_string(&req);
    let headers = req.headers().clone();
    let body = req.into_body();
    let gz = accepts_gzip(&headers);

    let result: Result<Resp, FsError> = match path.as_str() {
        "/api/fs/list" => {
            if method != Method::GET {
                Err(FsError::MethodNotAllowed)
            } else {
                list(&target, gz, &headers).await
            }
        }
        "/api/fs/read" => {
            if method != Method::GET {
                Err(FsError::MethodNotAllowed)
            } else {
                read_file(&target, gz).await
            }
        }
        "/api/fs/write" => {
            if method != Method::PUT {
                Err(FsError::MethodNotAllowed)
            } else {
                write_file(&target, &headers, body, gz).await
            }
        }
        "/api/fs/upload" => {
            if method != Method::PUT {
                Err(FsError::MethodNotAllowed)
            } else {
                upload_file(&target, &headers, body, gz).await
            }
        }
        "/api/fs/mkdir" => {
            if method != Method::POST {
                Err(FsError::MethodNotAllowed)
            } else {
                make_dir(&target, gz)
            }
        }
        "/api/fs/rename" => {
            if method != Method::POST {
                Err(FsError::MethodNotAllowed)
            } else {
                rename_path(&target, gz)
            }
        }
        "/api/fs/delete" => {
            if method != Method::DELETE {
                Err(FsError::MethodNotAllowed)
            } else {
                delete_path(&target, gz)
            }
        }
        "/api/fs/download" => {
            if method != Method::GET {
                Err(FsError::MethodNotAllowed)
            } else {
                download_file(&target, &headers, gz).await
            }
        }
        "/api/fs/archive" => {
            if method != Method::GET {
                Err(FsError::MethodNotAllowed)
            } else {
                archive::archive(&target, &headers).await
            }
        }
        _ => Err(FsError::NotFound),
    };

    match result {
        Ok(r) => r,
        Err(e) => fail_json(e.status(), e.code(), e.close_connection()),
    }
}

async fn list(target: &str, gz: bool, headers: &HeaderMap) -> Result<Resp, FsError> {
    let rel = qpath(target, "path")?;
    let abs = resolve_existing(&rel)?;
    let rd = stdfs::read_dir(&abs).map_err(map_io)?;
    struct Entry { name: String, kind: &'static str, size: u64 }
    let mut entries: Vec<Entry> = Vec::new();
    let mut truncated = false;
    for item in rd {
        let item = item.map_err(map_io)?;
        if entries.len() >= MAX_LIST_ENTRIES {
            truncated = true;
            break;
        }
        let name_os = item.file_name();
        let Some(name) = name_os.to_str() else {
            truncated = true;
            continue;
        };
        let ft = item.file_type().map_err(map_io)?;
        let mut kind: &'static str = if ft.is_dir() {
            "directory"
        } else if ft.is_file() {
            "file"
        } else if ft.is_symlink() {
            "sym_link"
        } else {
            "other"
        };
        let mut size = 0u64;
        if ft.is_symlink() {
            if let Ok(meta) = stdfs::metadata(item.path()) {
                kind = if meta.is_dir() { "directory" } else if meta.is_file() { "file" } else { "other" };
                if meta.is_file() {
                    size = meta.len();
                }
            }
        } else if ft.is_file() {
            if let Ok(meta) = item.metadata() {
                size = meta.len();
            }
        }
        entries.push(Entry { name: name.to_string(), kind, size });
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
    let payload = json!({"path": rel, "entries": arr, "truncated": truncated});
    let _ = headers;
    Ok(json_response_async(StatusCode::OK, &payload, gz).await)
}

async fn read_file(target: &str, gz: bool) -> Result<Resp, FsError> {
    let rel = qpath(target, "path")?;
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    let abs = resolve_existing(&rel)?;
    let meta = stdfs::metadata(&abs).map_err(map_io)?;
    if !meta.is_file() {
        return Err(FsError::NotAFile);
    }
    if meta.len() > MAX_READ as u64 {
        return Err(FsError::FileTooLarge);
    }
    let bytes = stdfs::read(&abs).map_err(map_io)?;
    if bytes.len() > MAX_READ {
        return Err(FsError::FileTooLarge);
    }
    if bytes.contains(&0) || std::str::from_utf8(&bytes).is_err() {
        return Err(FsError::BinaryFile);
    }
    let version = crate::util::content_version(&bytes);
    let content = String::from_utf8(bytes).map_err(|_| FsError::BinaryFile)?;
    let payload = json!({"path": rel, "content": content, "size": meta.len(), "version": version});
    Ok(json_response_async(StatusCode::OK, &payload, gz).await)
}

fn base_matches(abs: &Path, base: &[u8]) -> Result<bool, FsError> {
    if base.is_empty() {
        return Ok(true);
    }
    let meta = match stdfs::metadata(abs) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(map_io(e)),
    };
    if meta.len() > MAX_READ as u64 {
        return Ok(false);
    }
    let bytes = match stdfs::read(abs) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(map_io(e)),
    };
    if bytes.len() > MAX_READ {
        return Ok(false);
    }
    Ok(crate::util::content_version(&bytes).as_bytes() == base)
}

async fn write_file(target: &str, headers: &HeaderMap, body: Body, gz: bool) -> Result<Resp, FsError> {
    let rel = qpath(target, "path")?;
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    let base = qparam(target, "base")?.unwrap_or_default();
    let exclusive = qtext(target, "exclusive", "0")? == "1";
    if !crate::http::declares_body(headers).map_err(|_| FsError::BadBody)? {
        return Err(FsError::LengthRequired);
    }
    if let Some(cl) = crate::http::content_length(headers) {
        if cl > MAX_WRITE as u64 {
            return Err(FsError::BodyTooLarge);
        }
    }
    let body_bytes = crate::http::read_body_limited(body, MAX_WRITE).await.map_err(|e| match e {
        crate::http::BodyError::TooLarge => FsError::BodyTooLarge,
        crate::http::BodyError::Bad => FsError::BadBody,
    })?;
    let abs = resolve_write_target(&rel)?;
    metadata::ensure_regular_or_missing(&abs)?;
    if !base_matches(&abs, &base)? {
        return Err(FsError::ModifiedOnDisk);
    }
    let meta = if exclusive {
        None
    } else {
        metadata::existing_meta(&abs)?
    };
    let mut staged = metadata::Staged::create(&abs, meta)?;
    tokio::task::block_in_place(|| staged.write_all(&body_bytes)).map_err(map_io)?;
    staged.finish()?;
    if exclusive {
        staged.link_exclusive()?;
    } else {
        staged.replace()?;
    }
    eprintln!("写入 /{} ({} B)", crate::util::log_sanitize(&rel), body_bytes.len());
    let version = crate::util::content_version(&body_bytes);
    let payload = json!({"ok": true, "path": rel, "size": body_bytes.len(), "version": version});
    Ok(json_response(StatusCode::OK, &payload, gz))
}

async fn upload_file(target: &str, headers: &HeaderMap, body: Body, gz: bool) -> Result<Resp, FsError> {
    let rel = qpath(target, "path")?;
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    if !crate::http::declares_body(headers).map_err(|_| FsError::BadBody)? {
        return Err(FsError::LengthRequired);
    }
    if let Some(cl) = crate::http::content_length(headers) {
        if cl > MAX_UPLOAD as u64 {
            return Err(FsError::UploadTooLarge);
        }
    }
    let abs = resolve_write_target(&rel)?;
    metadata::ensure_regular_or_missing(&abs)?;
    let meta = metadata::existing_meta(&abs)?;
    let mut staged = metadata::Staged::create(&abs, meta)?;
    let mut stream = body.into_data_stream();
    let mut total: u64 = 0;
    let deadline = crate::http::upload_deadline(headers);
    loop {
        let next = tokio::time::timeout_at(deadline, stream.next())
            .await
            .map_err(|_| FsError::BadBody)?;
        let Some(chunk) = next else { break };
        let chunk = chunk.map_err(|_| FsError::BadBody)?;
        total += chunk.len() as u64;
        if total > MAX_UPLOAD as u64 {
            return Err(FsError::UploadTooLarge);
        }
        tokio::task::block_in_place(|| staged.write_all(&chunk)).map_err(map_io)?;
    }
    staged.finish()?;
    staged.replace()?;
    eprintln!("上传 /{} ({} B)", crate::util::log_sanitize(&rel), total);
    let payload = json!({"ok": true, "done": true, "path": rel, "offset": total});
    Ok(json_response(StatusCode::OK, &payload, gz))
}

fn make_dir(target: &str, gz: bool) -> Result<Resp, FsError> {
    let rel = qpath(target, "path")?;
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    let abs = join_abs("/", &rel);
    stdfs::create_dir_all(&abs).map_err(map_io)?;
    eprintln!("新建目录 /{}", crate::util::log_sanitize(&rel));
    Ok(json_response(StatusCode::OK, &json!({"ok": true}), gz))
}

fn rename_path(target: &str, gz: bool) -> Result<Resp, FsError> {
    let from_rel = qpath(target, "from")?;
    let to_rel = qpath(target, "to")?;
    if from_rel.is_empty() || to_rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    let overwrite = qtext(target, "overwrite", "0")? == "1";
    let from_abs = resolve_leaf(&from_rel)?;
    let to_abs = resolve_new(&to_rel)?;
    if from_abs == Path::new("/") {
        return Err(FsError::AccessDenied);
    }
    if !overwrite {
        if let Ok(_) = stdfs::symlink_metadata(&to_abs) {
            return Err(FsError::AlreadyExists);
        }
    }
    stdfs::rename(&from_abs, &to_abs).map_err(map_io)?;
    eprintln!("重命名 /{} -> /{}", crate::util::log_sanitize(&from_rel), crate::util::log_sanitize(&to_rel));
    Ok(json_response(StatusCode::OK, &json!({"ok": true}), gz))
}

fn delete_path(target: &str, gz: bool) -> Result<Resp, FsError> {
    let rel = qpath(target, "path")?;
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    let abs = resolve_leaf(&rel)?;
    if abs == Path::new("/") {
        return Err(FsError::AccessDenied);
    }
    let meta = stdfs::symlink_metadata(&abs).map_err(map_io)?;
    if meta.is_dir() {
        stdfs::remove_dir_all(&abs).map_err(map_io)?;
    } else {
        stdfs::remove_file(&abs).map_err(map_io)?;
    }
    eprintln!("删除 /{}", crate::util::log_sanitize(&rel));
    Ok(json_response(StatusCode::OK, &json!({"ok": true}), gz))
}

async fn download_file(target: &str, headers: &HeaderMap, _gz: bool) -> Result<Resp, FsError> {
    let rel = qpath(target, "path")?;
    if rel.is_empty() {
        return Err(FsError::InvalidPath);
    }
    let abs = resolve_existing(&rel)?;
    let meta = stdfs::metadata(&abs).map_err(map_io)?;
    if !meta.is_file() {
        return Err(FsError::NotAFile);
    }
    let size = meta.len();
    let mut file = tokio::fs::File::open(&abs).await.map_err(map_io)?;
    let name = basename(&rel);
    let disposition = content_disposition(&name);
    let mut hdrs = HeaderMap::new();
    hdrs.insert(axum::http::header::CONTENT_TYPE, "application/octet-stream".parse().unwrap());
    hdrs.insert(axum::http::header::CONTENT_DISPOSITION, disposition.parse().unwrap());
    hdrs.insert(axum::http::header::CACHE_CONTROL, "no-store".parse().unwrap());
    hdrs.insert("x-content-type-options", "nosniff".parse().unwrap());
    hdrs.insert(axum::http::header::CONTENT_LENGTH, size.to_string().parse().unwrap());
    let _ = headers;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<bytes::Bytes, std::io::Error>>(32);
    tokio::spawn(async move {
        let mut remaining = size;
        let mut buf = vec![0u8; 64 * 1024];
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            match file.read(&mut buf[..want]).await {
                Ok(0) => break,
                Ok(n) => {
                    remaining -= n as u64;
                    if tx.send(Ok(bytes::Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                        break;
                    }
                }
                Err(_) => {
                    let _ = tx.send(Err(std::io::Error::new(std::io::ErrorKind::Other, "read failed"))).await;
                    break;
                }
            }
        }
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    let mut builder = axum::response::Response::builder().status(StatusCode::OK);
    for (k, v) in hdrs.iter() {
        builder = builder.header(k, v);
    }
    let mut resp = builder.body(Body::from_stream(stream)).unwrap();
    crate::http::add_security_headers(&mut resp);
    Ok(resp)
}

pub fn kind_from_remote(ft: russh_sftp::protocol::FileType) -> &'static str {
    match ft {
        russh_sftp::protocol::FileType::Dir => "directory",
        russh_sftp::protocol::FileType::File => "file",
        russh_sftp::protocol::FileType::Symlink => "sym_link",
        russh_sftp::protocol::FileType::Other => "other",
    }
}

