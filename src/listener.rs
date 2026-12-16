//! 监听器包装：并发 TCP 连接上限、TCP keepalive 与 Nagle 关闭。
use axum::serve::Listener;
use std::io;
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

pub struct LimitedListener {
    inner: TcpListener,
    sem: Option<Arc<Semaphore>>,
}

pub struct LimitedIo {
    stream: TcpStream,
    _permit: Option<OwnedSemaphorePermit>,
    header_done: bool,
    header_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
    header_tail: Vec<u8>,
    write_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl LimitedListener {
    pub fn new(inner: TcpListener, max_connections: u32) -> Self {
        Self {
            inner,
            sem: if max_connections > 0 {
                Some(Arc::new(Semaphore::new(max_connections as usize)))
            } else {
                None
            },
        }
    }
}

fn tune_socket(stream: &TcpStream) {
    let _ = stream.set_nodelay(true);
    let fd = stream.as_raw_fd();
    unsafe {
        let one: libc::c_int = 1;
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_KEEPALIVE,
            &one as *const _ as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
        #[cfg(target_os = "linux")]
        {
            let idle: libc::c_int = 60;
            let interval: libc::c_int = 15;
            let count: libc::c_int = 4;
            libc::setsockopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, &idle as *const _ as *const libc::c_void, 4);
            libc::setsockopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, &interval as *const _ as *const libc::c_void, 4);
            libc::setsockopt(fd, libc::IPPROTO_TCP, libc::TCP_KEEPCNT, &count as *const _ as *const libc::c_void, 4);
        }
    }
}

impl Listener for LimitedListener {
    type Io = LimitedIo;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (stream, addr) = match self.inner.accept().await {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("accept 失败: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let permit = match &self.sem {
                Some(sem) => match sem.clone().try_acquire_owned() {
                    Ok(p) => Some(p),
                    Err(_) => {
                        drop(stream);
                        continue;
                    }
                },
                None => None,
            };
            tune_socket(&stream);
            let io = LimitedIo {
                stream,
                _permit: permit,
                header_done: false,
                header_deadline: Some(Box::pin(tokio::time::sleep(Duration::from_secs(30)))),
                header_tail: Vec::with_capacity(4),
                write_deadline: None,
            };
            return (io, addr);
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

impl LimitedIo {
    fn note_header_bytes(&mut self, bytes: &[u8]) -> bool {
        let mut window = std::mem::take(&mut self.header_tail);
        window.extend_from_slice(bytes);
        let mut found = false;
        if window.len() >= 4 {
            for i in 0..=window.len() - 4 {
                if window[i..i + 4] == [b'\r', b'\n', b'\r', b'\n'] {
                    found = true;
                    break;
                }
            }
        }
        if !found {
            let keep = window.len().min(3);
            let start = window.len() - keep;
            self.header_tail = window[start..].to_vec();
        }
        found
    }
}

impl AsyncRead for LimitedIo {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if !this.header_done {
            if let Some(deadline) = this.header_deadline.as_mut() {
                if deadline.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "request header timeout")));
                }
            }
        }
        let before = buf.filled().len();
        let result = Pin::new(&mut this.stream).poll_read(cx, buf);
        if !this.header_done {
            if let Poll::Ready(Ok(())) = &result {
                let filled = buf.filled();
                if filled.len() > before {
                    let new_bytes = &filled[before..];
                    if this.note_header_bytes(new_bytes) {
                        this.header_done = true;
                        this.header_deadline = None;
                    }
                }
            }
        }
        result
    }
}

impl AsyncWrite for LimitedIo {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.write_deadline.is_none() {
            this.write_deadline = Some(Box::pin(tokio::time::sleep(Duration::from_secs(60))));
        }
        if let Some(deadline) = this.write_deadline.as_mut() {
            if deadline.as_mut().poll(cx).is_ready() {
                return Poll::Ready(Err(io::Error::new(io::ErrorKind::TimedOut, "response write timeout")));
            }
        }
        let result = Pin::new(&mut this.stream).poll_write(cx, buf);
        if matches!(result, Poll::Ready(_)) {
            this.write_deadline = None;
        }
        result
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().stream).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().stream).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }
}
