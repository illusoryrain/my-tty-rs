//! 原子写入的临时文件与元数据恢复（平台分发）。
#[cfg(unix)]
#[path = "metadata_unix.rs"]
mod imp;
#[cfg(windows)]
#[path = "metadata_windows.rs"]
mod imp;

pub use imp::*;
