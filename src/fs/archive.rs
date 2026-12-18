use super::path::*;
use super::{map_io, FsError};
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::time::UNIX_EPOCH;
use tokio::sync::mpsc;

pub const MAX_TAR_ENTRIES: usize = 50_000;
pub const MAX_TAR_BYTES: u64 = 8 * 1024 * 1024 * 1024;

struct ChannelWriter {
    tx: mpsc::Sender<Result<Bytes, io::Error>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.tx
            .blocking_send(Ok(Bytes::copy_from_slice(buf)))
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "client closed"))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct TarState {
    entries: usize,
    bytes: u64,
    truncated: bool,
}

fn append_dir_entry<W: Write>(builder: &mut tar::Builder<W>, path: &str, mode: u32, mtime: u64) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Directory);
    header.set_size(0);
    header.set_mode(mode & 0o7777);
    header.set_mtime(mtime);
    header.set_cksum();
    builder.append_data(&mut header, path, io::empty())
}

fn append_file_entry<W: Write>(
    builder: &mut tar::Builder<W>,
    tar_path: &str,
    src: &Path,
    meta: &fs::Metadata,
) -> io::Result<()> {
    let mut file = fs::File::open(src)?;
    let size = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mode = {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode()
        }
        #[cfg(not(unix))]
        {
            0o644
        }
    };
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(size);
    header.set_mode(mode & 0o7777);
    header.set_mtime(mtime);
    header.set_cksum();
    builder.append_data(&mut header, tar_path, &mut file)
}

fn walk_tar<W: Write>(
    builder: &mut tar::Builder<W>,
    state: &mut TarState,
    dir: &Path,
    prefix: &str,
    depth: u32,
) -> io::Result<()> {
    if state.truncated {
        return Ok(());
    }
    if depth > 64 {
        state.truncated = true;
        return Ok(());
    }
    let Ok(rd) = fs::read_dir(dir) else { return Ok(()) };
    for ent in rd.flatten() {
        if state.truncated {
            return Ok(());
        }
        if state.entries >= MAX_TAR_ENTRIES {
            state.truncated = true;
            return Ok(());
        }
        let name_os = ent.file_name();
        let Some(name) = name_os.to_str() else { continue };
        let path = ent.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        let tar_path = format!("{prefix}/{name}");
        if meta.is_dir() {
            state.entries += 1;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mode = {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    meta.permissions().mode()
                }
                #[cfg(not(unix))]
                {
                    0o755
                }
            };
            append_dir_entry(builder, &tar_path, mode, mtime)?;
            walk_tar(builder, state, &path, &tar_path, depth + 1)?;
        } else if meta.is_file() {
            if meta.len() > MAX_TAR_BYTES.saturating_sub(1).saturating_sub(state.bytes) {
                state.truncated = true;
                return Ok(());
            }
            state.entries += 1;
            state.bytes += meta.len();
            append_file_entry(builder, &tar_path, &path, &meta)?;
        }
    }
    Ok(())
}

pub async fn archive(target: &str, _headers: &HeaderMap) -> Result<Response, FsError> {
    let raw = crate::util::query_param_raw(target, "path").map_err(|_| FsError::InvalidQuery)?;
    let rel = normalize(&raw.unwrap_or_default())?;
    let abs = resolve_existing(&rel)?;
    let meta = fs::metadata(&abs).map_err(map_io)?;
    if !meta.is_dir() {
        return Err(FsError::NotDir);
    }
    let base = basename(&rel);
    let root_name = if base.is_empty() { "root".to_string() } else { base };
    let tar_name = format!("{root_name}.tar");
    let disposition = content_disposition(&tar_name);

    let (tx, rx) = mpsc::channel::<Result<Bytes, io::Error>>(32);
    let root_abs = abs.clone();
    let root_prefix = root_name.clone();
    tokio::task::spawn_blocking(move || {
        let writer = ChannelWriter { tx: tx.clone() };
        let mut builder = tar::Builder::new(writer);
        let mut state = TarState { entries: 0, bytes: 0, truncated: false };
        let _ = append_dir_entry(&mut builder, &format!("{root_prefix}/"), 0o755, 0);
        let _ = walk_tar(&mut builder, &mut state, &root_abs, &root_prefix, 0);
        if state.truncated {
            let note = "归档内容超过服务端上限，已截断。请改为下载子目录，或单独下载文件。\n本文件由 my-tty 自动生成。\n";
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(note.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_cksum();
            let _ = builder.append_data(&mut header, "MY-TTY-TRUNCATED.txt", note.as_bytes());
        }
        let _ = builder.finish();
        drop(builder);
        drop(tx);
    });

    let stream = tokio_stream::wrappers::ReceiverStream::new(rx);
    let body = Body::from_stream(stream);
    let mut resp = Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, "application/x-tar")
        .header(axum::http::header::CONTENT_DISPOSITION, disposition)
        .header(axum::http::header::CACHE_CONTROL, "no-store")
        .header("x-content-type-options", "nosniff")
        .body(body)
        .unwrap();
    crate::http::add_security_headers(&mut resp);
    Ok(resp)
}
