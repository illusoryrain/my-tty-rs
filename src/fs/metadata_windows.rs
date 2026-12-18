//! Windows 原子写入实现：同目录临时文件 + 替换，不保留 Unix 专有元数据。
use crate::fs::{map_io, FsError};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub struct FileMeta;

pub fn ensure_regular_or_missing(abs: &Path) -> Result<(), FsError> {
    match fs::symlink_metadata(abs) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(FsError::NotAFile);
            }
            Ok(())
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(map_io(e)),
    }
}

pub fn existing_meta(abs: &Path) -> Result<Option<FileMeta>, FsError> {
    match fs::symlink_metadata(abs) {
        Ok(meta) if meta.file_type().is_file() => Ok(Some(FileMeta)),
        Ok(_) => Err(FsError::MetadataUnsafe),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(map_io(e)),
    }
}

pub struct Staged {
    path: PathBuf,
    target: PathBuf,
    file: Option<File>,
    committed: bool,
}

impl Staged {
    pub fn create(target: &Path, _meta: Option<FileMeta>) -> Result<Self, FsError> {
        let parent = target.parent().unwrap_or(Path::new("\\"));
        let mut tmp_path = PathBuf::new();
        let mut file = None;
        for _ in 0..16 {
            let rand: [u8; 8] = crate::util::random_bytes();
            let hex = crate::util::hex_lower(&rand);
            tmp_path = parent.join(format!(".my-tty-tmp-{hex}"));
            match OpenOptions::new().write(true).create_new(true).open(&tmp_path) {
                Ok(f) => {
                    file = Some(f);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(map_io(e)),
            }
        }
        let Some(file) = file else {
            return Err(FsError::Io);
        };
        Ok(Self { path: tmp_path, target: target.to_path_buf(), file: Some(file), committed: false })
    }

    pub fn write_all(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self.file.as_mut() {
            Some(f) => f.write_all(data),
            None => Err(std::io::Error::new(std::io::ErrorKind::Other, "closed")),
        }
    }

    pub fn finish(&mut self) -> Result<(), FsError> {
        if let Some(f) = self.file.as_mut() {
            f.flush().map_err(map_io)?;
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
            Err(e) => Err(map_io(e)),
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
