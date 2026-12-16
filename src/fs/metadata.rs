//! 原子写入的临时文件与元数据恢复（mode/owner/xattr、硬链接保护）。
use super::{map_io, FsError};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct FileMeta {
    pub uid: u32,
    pub gid: u32,
    pub mode: u32,
    pub xattrs: Vec<(CString, Vec<u8>)>,
}

fn cpath(p: &Path) -> Result<CString, FsError> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| FsError::InvalidPath)
}

fn should_preserve_xattr(name: &[u8]) -> bool {
    name.starts_with(b"user.")
        || name.starts_with(b"system.posix_acl_")
        || name == b"security.capability"
}

fn read_xattrs(fd: i32) -> Result<Vec<(CString, Vec<u8>)>, FsError> {
    let len = unsafe { libc::flistxattr(fd, std::ptr::null_mut(), 0) };
    if len < 0 {
        let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
        if err == libc::ENOTSUP || err == libc::EOPNOTSUPP {
            return Ok(Vec::new());
        }
        return Err(FsError::MetadataUnsafe);
    }
    if len == 0 {
        return Ok(Vec::new());
    }
    let mut names = vec![0u8; len as usize];
    let n = unsafe { libc::flistxattr(fd, names.as_mut_ptr() as *mut libc::c_char, names.len()) };
    if n < 0 || n as usize > names.len() {
        return Err(FsError::MetadataUnsafe);
    }
    let mut out = Vec::new();
    let mut at = 0usize;
    let end_n = n as usize;
    while at < end_n {
        let Some(rel_end) = names[at..end_n].iter().position(|b| *b == 0) else {
            return Err(FsError::MetadataUnsafe);
        };
        let raw_name = &names[at..at + rel_end];
        at += rel_end + 1;
        if !should_preserve_xattr(raw_name) {
            continue;
        }
        let name = CString::new(raw_name).map_err(|_| FsError::MetadataUnsafe)?;
        let vlen = unsafe { libc::fgetxattr(fd, name.as_ptr(), std::ptr::null_mut(), 0) };
        if vlen < 0 {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
            if err == libc::ENODATA {
                continue;
            }
            return Err(FsError::MetadataUnsafe);
        }
        let mut value = vec![0u8; vlen as usize];
        let got = unsafe { libc::fgetxattr(fd, name.as_ptr(), value.as_mut_ptr() as *mut libc::c_void, value.len()) };
        if got != vlen {
            return Err(FsError::MetadataUnsafe);
        }
        out.push((name, value));
    }
    Ok(out)
}

/// Target must be a regular file or missing; FIFOs/devices/directories are rejected.
pub fn ensure_regular_or_missing(abs: &Path) -> Result<(), FsError> {
    match fs::symlink_metadata(abs) {
        Ok(meta) => {
            if !meta.is_file() {
                return Err(FsError::NotAFile);
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(map_io(e)),
    }
}

/// Read metadata of an existing regular file; reject hardlinked or foreign-owned files.
pub fn existing_meta(abs: &Path) -> Result<Option<FileMeta>, FsError> {
    let c = cpath(abs)?;
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        let err = std::io::Error::last_os_error();
        return match err.raw_os_error() {
            Some(libc::ENOENT) => Ok(None),
            Some(libc::ELOOP) => Err(FsError::MetadataUnsafe),
            _ => Err(map_io(err)),
        };
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let raw_fd = file.as_raw_fd();
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(raw_fd, &mut st) } != 0 {
        return Err(FsError::MetadataUnsafe);
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(FsError::MetadataUnsafe);
    }
    if st.st_nlink > 1 || st.st_uid != unsafe { libc::geteuid() } {
        return Err(FsError::MetadataUnsafe);
    }
    let xattrs = read_xattrs(raw_fd)?;
    Ok(Some(FileMeta {
        uid: st.st_uid,
        gid: st.st_gid,
        mode: st.st_mode & 0o7777,
        xattrs,
    }))
}

pub struct Staged {
    path: PathBuf,
    target: PathBuf,
    file: Option<File>,
    meta: Option<FileMeta>,
    final_mode: Option<u32>,
    committed: bool,
}

impl Staged {
    pub fn create(target: &Path, meta: Option<FileMeta>) -> Result<Self, FsError> {
        let parent = target.parent().unwrap_or(Path::new("/"));
        let mut tmp_path = PathBuf::new();
        let mut fd = -1;
        for _ in 0..16 {
            let rand: [u8; 8] = crate::util::random_bytes();
            let hex = crate::util::hex_lower(&rand);
            tmp_path = parent.join(format!(".my-tty-tmp-{hex}"));
            let c = cpath(&tmp_path)?;
            fd = unsafe {
                libc::open(
                    c.as_ptr(),
                    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
                    0o666,
                )
            };
            if fd >= 0 {
                break;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EEXIST) {
                return Err(map_io(err));
            }
        }
        if fd < 0 {
            return Err(FsError::Io(std::io::Error::new(std::io::ErrorKind::Other, "temp create failed")));
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            unsafe { libc::close(fd) };
            let _ = fs::remove_file(&tmp_path);
            return Err(FsError::MetadataUnsafe);
        }
        let final_mode = if meta.is_none() { Some(st.st_mode & 0o7777) } else { None };
        if unsafe { libc::fchmod(fd, 0o600) } != 0 {
            unsafe { libc::close(fd) };
            let _ = fs::remove_file(&tmp_path);
            return Err(FsError::MetadataUnsafe);
        }
        let file = unsafe { File::from_raw_fd(fd) };
        Ok(Self {
            path: tmp_path,
            target: target.to_path_buf(),
            file: Some(file),
            meta,
            final_mode,
            committed: false,
        })
    }

    pub fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.write_all(data),
            None => Err(std::io::Error::new(std::io::ErrorKind::Other, "closed")),
        }
    }

    pub fn finish(&mut self) -> Result<(), FsError> {
        let file = self.file.as_ref().ok_or(FsError::MetadataUnsafe)?;
        let fd = file.as_raw_fd();
        if let Some(meta) = &self.meta {
            if unsafe { libc::fchown(fd, meta.uid, meta.gid) } != 0 {
                return Err(FsError::MetadataUnsafe);
            }
            let mut has_access_acl = false;
            for (name, value) in &meta.xattrs {
                if name.as_bytes() == b"system.posix_acl_access" {
                    has_access_acl = true;
                }
                if unsafe {
                    libc::fsetxattr(
                        fd,
                        name.as_ptr(),
                        value.as_ptr() as *const libc::c_void,
                        value.len(),
                        0,
                    )
                } != 0
                {
                    return Err(FsError::MetadataUnsafe);
                }
            }
            if !has_access_acl {
                let name = CString::new("system.posix_acl_access").unwrap();
                let rc = unsafe { libc::fremovexattr(fd, name.as_ptr()) };
                if rc != 0 {
                    let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0);
                    if err != libc::ENODATA && err != libc::ENOTSUP && err != libc::EOPNOTSUPP {
                        return Err(FsError::MetadataUnsafe);
                    }
                }
            }
            if unsafe { libc::fchmod(fd, meta.mode) } != 0 {
                return Err(FsError::MetadataUnsafe);
            }
        } else if let Some(mode) = self.final_mode {
            if unsafe { libc::fchmod(fd, mode) } != 0 {
                return Err(FsError::MetadataUnsafe);
            }
        }
        Ok(())
    }

    pub fn replace(mut self) -> Result<(), FsError> {
        self.file.take();
        fs::rename(&self.path, &self.target).map_err(map_io)?;
        self.committed = true;
        Ok(())
    }

    pub fn link_exclusive(mut self) -> Result<(), FsError> {
        self.file.take();
        match fs::hard_link(&self.path, &self.target) {
            Ok(()) => {
                let _ = fs::remove_file(&self.path);
                self.committed = true;
                Ok(())
            }
            Err(e) => match e.raw_os_error() {
                Some(libc::EEXIST) => Err(FsError::AlreadyExists),
                _ => Err(map_io(e)),
            },
        }
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        if !self.committed {
            self.file.take();
            let _ = fs::remove_file(&self.path);
        }
    }
}

