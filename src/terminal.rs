//! 常驻 PTY/SSH 会话管理器、环形输出缓冲与前端 Attachment。
use crate::auth::Auth;
use crate::config::Config;
use crate::pty;
use crate::ssh::client::RemoteConn;
use portable_pty::{Child, MasterPty};
use russh::ChannelMsg;
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

pub const RING_CAP: usize = 512 * 1024;
pub const CLOSED_GRACE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub enum OutMsg {
    Text(String),
    Binary(bytes::Bytes),
    Close(Option<(u16, String)>),
}

#[derive(Clone)]
pub struct Attachment {
    pub id: u64,
    pub out_tx: mpsc::Sender<OutMsg>,
    pub alive: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lifecycle {
    Active,
    Closing,
    Closed,
}

pub struct SessionState {
    pub ring: VecDeque<u8>,
    pub total: u64,
    pub lifecycle: Lifecycle,
    pub closed_at: Option<Instant>,
    pub last_activity: Instant,
    pub attachment: Option<Attachment>,
    pub cwd_valid: bool,
    pub cwd: String,
}

impl SessionState {
    fn new() -> Self {
        Self {
            ring: VecDeque::new(),
            total: 0,
            lifecycle: Lifecycle::Active,
            closed_at: None,
            last_activity: Instant::now(),
            attachment: None,
            cwd_valid: false,
            cwd: String::new(),
        }
    }

    fn start_abs(&self) -> u64 {
        self.total - self.ring.len() as u64
    }

    fn append(&mut self, data: &[u8]) {
        self.total += data.len() as u64;
        if data.len() >= RING_CAP {
            self.ring.clear();
            self.ring.extend(&data[data.len() - RING_CAP..]);
            return;
        }
        let overflow = self.ring.len() + data.len();
        if overflow > RING_CAP {
            let drop = overflow - RING_CAP;
            self.ring.drain(..drop);
        }
        self.ring.extend(data);
    }
}

pub struct LocalPty {
    master: StdMutex<Option<Box<dyn MasterPty + Send>>>,
    child: StdMutex<Option<Box<dyn Child + Send + Sync>>>,
    pid: Option<u32>,
    input_tx: mpsc::Sender<Vec<u8>>,
}

pub struct Session {
    pub id: [u8; 16],
    pub auth_session: [u8; 16],
    pub state: StdMutex<SessionState>,
    stop_tx: watch::Sender<bool>,
    closed_tx: watch::Sender<bool>,
    tasks: StdMutex<Vec<JoinHandle<()>>>,
    local: Option<LocalPty>,
    pub remote: Option<Arc<RemoteConn>>,
}

impl Session {
    pub fn subscribe_closed(&self) -> watch::Receiver<bool> {
        self.closed_tx.subscribe()
    }

    pub fn hex_id(&self) -> String {
        crate::util::hex_lower(&self.id)
    }

    pub async fn write_input(&self, data: Vec<u8>) {
        if let Some(remote) = &self.remote {
            let _ = remote.write_input(data).await;
        } else if let Some(local) = &self.local {
            let _ = local.input_tx.send(data).await;
        }
    }

    pub async fn resize(&self, cols: u16, rows: u16) {
        if let Some(remote) = &self.remote {
            remote.resize(cols, rows).await;
        } else if let Some(local) = &self.local {
            if let Some(master) = local.master.lock().unwrap().as_ref() {
                pty::resize_master(master.as_ref(), cols, rows);
            }
        }
    }

}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachError {
    Unauthorized,
    RemoteSessionExpired,
    TooManySessions,
    PtyFailed,
}

pub struct Manager {
    cfg: Arc<Config>,
    auth: Arc<Auth>,
    sessions: StdMutex<HashMap<[u8; 16], Arc<Session>>>,
    next_att: AtomicU64,
}

fn now_instant() -> Instant {
    Instant::now()
}

impl Manager {
    pub fn new(cfg: Arc<Config>, auth: Arc<Auth>) -> Arc<Self> {
        Arc::new(Self {
            cfg,
            auth,
            sessions: StdMutex::new(HashMap::new()),
            next_att: AtomicU64::new(1),
        })
    }

    fn next_attachment_id(&self) -> u64 {
        self.next_att.fetch_add(1, Ordering::Relaxed)
    }

    fn ensure_capacity_locked(&self, map: &mut HashMap<[u8; 16], Arc<Session>>) -> Result<Option<Arc<Session>>, AttachError> {
        let cap = self.cfg.max_terminals;
        if cap == 0 || map.len() < cap as usize {
            return Ok(None);
        }
        let mut victim_key: Option<[u8; 16]> = None;
        let mut best_score: Option<(u8, Instant)> = None;
        for (id, s) in map.iter() {
            let st = s.state.lock().unwrap();
            if st.attachment.is_some() {
                continue;
            }
            let closed_rank = if st.lifecycle != Lifecycle::Active { 0u8 } else { 1u8 };
            let candidate = (closed_rank, st.last_activity);
            if best_score
                .map(|b| candidate.0 < b.0 || (candidate.0 == b.0 && candidate.1 < b.1))
                .unwrap_or(true)
            {
                best_score = Some(candidate);
                victim_key = Some(*id);
            }
        }
        let Some(key) = victim_key else {
            return Err(AttachError::TooManySessions);
        };
        let victim = map.remove(&key);
        Ok(victim)
    }

    pub async fn attach(
        &self,
        session_id: Option<[u8; 16]>,
        offset: u64,
        remote_only: bool,
        auth_session: [u8; 16],
        out_tx: mpsc::Sender<OutMsg>,
        alive: Arc<AtomicBool>,
    ) -> Result<(Arc<Session>, u64), AttachError> {
        if !self.auth.session_valid(&auth_session) {
            return Err(AttachError::Unauthorized);
        }
        if let Some(sid) = session_id {
            let found = self.sessions.lock().unwrap().get(&sid).cloned();
            if let Some(s) = found {
                let (owned, reusable, detached) = {
                    let st = s.state.lock().unwrap();
                    (
                        s.auth_session == auth_session,
                        s.auth_session == auth_session && st.lifecycle == Lifecycle::Active,
                        st.attachment.is_none(),
                    )
                };
                if reusable {
                    let att_id = self.attach_to_session(&s, offset, out_tx, alive);
                    return Ok((s, att_id));
                }
                if owned && !reusable && detached && !remote_only {
                    self.remove_and_stop(&sid, Some(s.clone()));
                    // fall through to create a new local session
                } else if remote_only {
                    return Err(AttachError::RemoteSessionExpired);
                }
            } else if remote_only {
                return Err(AttachError::RemoteSessionExpired);
            }
        } else if remote_only {
            return Err(AttachError::RemoteSessionExpired);
        }

        self.create_local_and_attach(offset, auth_session, out_tx, alive).await
    }

    async fn create_local_and_attach(
        &self,
        offset: u64,
        auth_session: [u8; 16],
        out_tx: mpsc::Sender<OutMsg>,
        alive: Arc<AtomicBool>,
    ) -> Result<(Arc<Session>, u64), AttachError> {
        let mut victim: Option<Arc<Session>> = None;
        {
            let mut map = self.sessions.lock().unwrap();
            if let Some(v) = self.ensure_capacity_locked(&mut map)? {
                victim = Some(v);
            }
        }
        if let Some(v) = victim {
            tokio::spawn(stop_session_async(v));
        }
        let session = spawn_local_session(self.cfg.as_ref(), auth_session)?;
        {
            let mut map = self.sessions.lock().unwrap();
            map.insert(session.id, session.clone());
        }
        eprintln!(
            "会话创建 sid={} pid={}",
            &session.hex_id()[..8],
            session
                .local
                .as_ref()
                .and_then(|l| l.pid)
                .map(|p| p as i64)
                .unwrap_or(-1)
        );
        let att_id = self.attach_to_session(&session, offset, out_tx, alive);
        Ok((session, att_id))
    }

    pub async fn attach_remote(
        &self,
        remote: Arc<RemoteConn>,
        offset: u64,
        auth_session: [u8; 16],
        out_tx: mpsc::Sender<OutMsg>,
        alive: Arc<AtomicBool>,
    ) -> Result<(Arc<Session>, u64), AttachError> {
        if !self.auth.session_valid(&auth_session) {
            return Err(AttachError::Unauthorized);
        }
        let read_half = match remote.take_terminal_read().await {
            Some(r) => r,
            None => return Err(AttachError::RemoteSessionExpired),
        };
        let capacity = {
            let mut map = self.sessions.lock().unwrap();
            self.ensure_capacity_locked(&mut map)
        };
        let victim = match capacity {
            Ok(v) => v,
            Err(e) => {
                remote.close().await;
                return Err(e);
            }
        };
        if let Some(v) = victim {
            tokio::spawn(stop_session_async(v));
        }
        let id: [u8; 16] = crate::util::random_bytes();
        let (stop_tx, stop_rx) = watch::channel(false);
        let (closed_tx, _) = watch::channel(false);
        let session = Arc::new(Session {
            id,
            auth_session,
            state: StdMutex::new(SessionState::new()),
            stop_tx,
            closed_tx,
            tasks: StdMutex::new(Vec::new()),
            local: None,
            remote: Some(remote.clone()),
        });
        {
            let mut map = self.sessions.lock().unwrap();
            map.insert(session.id, session.clone());
        }
        let s2 = session.clone();
        let remote2 = remote.clone();
        let handle = tokio::spawn(async move {
            pump_remote(s2, stop_rx, remote2, read_half).await;
        });
        session.tasks.lock().unwrap().push(handle);
        eprintln!("远程会话创建 sid={}", &session.hex_id()[..8]);
        let att_id = self.attach_to_session(&session, offset, out_tx, alive);
        Ok((session, att_id))
    }

    fn attach_to_session(&self, session: &Arc<Session>, offset: u64, out_tx: mpsc::Sender<OutMsg>, alive: Arc<AtomicBool>) -> u64 {
        let mut st = session.state.lock().unwrap();
        if let Some(old) = st.attachment.take() {
            old.alive.store(false, Ordering::Release);
            let _ = old.out_tx.try_send(OutMsg::Close(Some((4001, "taken over".to_string()))));
        }
        let total = st.total;
        let start_abs = st.start_abs();
        let mut from = offset.min(total);
        let mut gap_lost: u64 = 0;
        if from < start_abs {
            gap_lost = start_abs - from;
            from = start_abs;
        }
        let _ = out_tx.try_send(OutMsg::Text(format!(
            "{{\"t\":\"ready\",\"session\":\"{}\",\"offset\":{}}}",
            session.hex_id(),
            from
        )));
        if gap_lost > 0 {
            let _ = out_tx.try_send(OutMsg::Text(format!("{{\"t\":\"gap\",\"lost\":{gap_lost}}}")));
        }
        let count = (total - from) as usize;
        if count > 0 {
            let skip = (from - start_abs) as usize;
            let data: Vec<u8> = st.ring.iter().skip(skip).take(count).copied().collect();
            for chunk in data.chunks(64 * 1024) {
                let _ = out_tx.try_send(OutMsg::Binary(bytes::Bytes::copy_from_slice(chunk)));
            }
        }
        if st.cwd_valid {
            if let Some(msg) = cwd_msg(&st.cwd) {
                let _ = out_tx.try_send(OutMsg::Text(msg));
            }
        }
        let att_id = self.next_attachment_id();
        let att = Attachment { id: att_id, out_tx: out_tx.clone(), alive: alive.clone() };
        if st.lifecycle == Lifecycle::Closed {
            let _ = out_tx.try_send(OutMsg::Text("{\"t\":\"exit\"}".to_string()));
            let _ = out_tx.try_send(OutMsg::Close(None));
        } else {
            st.attachment = Some(att);
        }
        st.last_activity = now_instant();
        att_id
    }

    pub fn detach(&self, session: &Arc<Session>, att_id: u64) {
        let mut st = session.state.lock().unwrap();
        if let Some(att) = &st.attachment {
            if att.id == att_id {
                st.attachment = None;
            }
        }
        st.last_activity = now_instant();
    }

    pub async fn destroy_session(&self, session: &Arc<Session>) {
        let removed = {
            let mut map = self.sessions.lock().unwrap();
            match map.get(&session.id) {
                Some(s) if Arc::ptr_eq(s, session) => map.remove(&session.id),
                _ => None,
            }
        };
        let _ = removed;
        stop_session_async(session.clone()).await;
    }

    fn remove_and_stop(&self, id: &[u8; 16], session: Option<Arc<Session>>) {
        {
            let mut map = self.sessions.lock().unwrap();
            map.remove(id);
        }
        if let Some(s) = session {
            tokio::spawn(stop_session_async(s));
        }
    }

    pub fn revoke_auth_session(&self, owner: [u8; 16]) {
        let mut victims: Vec<Arc<Session>> = Vec::new();
        {
            let mut map = self.sessions.lock().unwrap();
            let ids: Vec<[u8; 16]> = map
                .iter()
                .filter(|(_, s)| s.auth_session == owner)
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                if let Some(s) = map.remove(&id) {
                    victims.push(s);
                }
            }
        }
        for s in victims {
            tokio::spawn(stop_session_async(s));
        }
    }

    pub fn enforce_auth(&self) {
        let mut victims: Vec<Arc<Session>> = Vec::new();
        {
            let mut map = self.sessions.lock().unwrap();
            let ids: Vec<[u8; 16]> = map
                .iter()
                .filter(|(_, s)| !self.auth.session_valid(&s.auth_session))
                .map(|(id, _)| *id)
                .collect();
            for id in ids {
                if let Some(s) = map.remove(&id) {
                    victims.push(s);
                }
            }
        }
        for s in victims {
            tokio::spawn(stop_session_async(s));
        }
    }

    pub fn sweep(&self) {
        let idle_limit = if self.cfg.pty_idle_minutes == 0 {
            None
        } else {
            Some(Duration::from_secs(self.cfg.pty_idle_minutes as u64 * 60))
        };
        let now = now_instant();
        let mut victims: Vec<Arc<Session>> = Vec::new();
        {
            let mut map = self.sessions.lock().unwrap();
            let ids: Vec<[u8; 16]> = map
                .iter()
                .filter_map(|(id, s)| {
                    let st = s.state.lock().unwrap();
                    if st.attachment.is_some() {
                        return None;
                    }
                    let expired = match st.lifecycle {
                        Lifecycle::Closing => true,
                        Lifecycle::Closed => st.closed_at.map(|t| now.duration_since(t) > CLOSED_GRACE).unwrap_or(true),
                        Lifecycle::Active => match idle_limit {
                            Some(limit) => now.duration_since(st.last_activity) > limit,
                            None => true,
                        },
                    };
                    if expired { Some(*id) } else { None }
                })
                .collect();
            for id in ids {
                if let Some(s) = map.remove(&id) {
                    victims.push(s);
                }
            }
        }
        for s in victims {
            tokio::spawn(stop_session_async(s));
        }
    }

    pub fn get_remote(&self, id: &[u8; 16], owner: &[u8; 16]) -> Option<Arc<Session>> {
        let map = self.sessions.lock().unwrap();
        let s = map.get(id)?;
        if s.auth_session != *owner {
            return None;
        }
        if s.remote.is_none() {
            return None;
        }
        let st = s.state.lock().unwrap();
        if st.lifecycle != Lifecycle::Active {
            return None;
        }
        drop(st);
        Some(s.clone())
    }

    pub async fn shutdown(&self) {
        let all: Vec<Arc<Session>> = {
            let mut map = self.sessions.lock().unwrap();
            map.drain().map(|(_, s)| s).collect()
        };
        for s in &all {
            let st = s.state.lock().unwrap();
            if let Some(att) = &st.attachment {
                att.alive.store(false, Ordering::Release);
                let _ = att.out_tx.try_send(OutMsg::Close(None));
            }
            drop(st);
        }
        futures_util::future::join_all(all.into_iter().map(stop_session_async)).await;
    }
}

fn spawn_local_session(cfg: &Config, auth_session: [u8; 16]) -> Result<Arc<Session>, AttachError> {
    let spawned = pty::spawn_local(&cfg.shell, 80, 24).map_err(|_| AttachError::PtyFailed)?;
    let pty::SpawnedPty { master, reader, writer, child, pid } = spawned;
    let (out_tx, out_rx) = mpsc::channel::<bytes::Bytes>(64);
    std::thread::spawn(move || {
        let mut reader = reader;
        let mut buf = [0u8; 64 * 1024];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if out_tx.blocking_send(bytes::Bytes::copy_from_slice(&buf[..n])).is_err() {
                        break;
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
    let (input_tx, mut input_rx) = mpsc::channel::<Vec<u8>>(256);
    std::thread::spawn(move || {
        let mut writer = writer;
        while let Some(data) = input_rx.blocking_recv() {
            if writer.write_all(&data).is_err() {
                break;
            }
        }
    });
    let local = LocalPty {
        master: StdMutex::new(Some(master)),
        child: StdMutex::new(Some(child)),
        pid,
        input_tx,
    };
    let id: [u8; 16] = crate::util::random_bytes();
    let (stop_tx, stop_rx) = watch::channel(false);
    let (closed_tx, _) = watch::channel(false);
    let session = Arc::new(Session {
        id,
        auth_session,
        state: StdMutex::new(SessionState::new()),
        stop_tx,
        closed_tx,
        tasks: StdMutex::new(Vec::new()),
        local: Some(local),
        remote: None,
    });
    let s2 = session.clone();
    let handle = tokio::spawn(async move {
        pump_local(s2, stop_rx, out_rx).await;
    });
    session.tasks.lock().unwrap().push(handle);
    Ok(session)
}

fn emit_output(session: &Arc<Session>, data: bytes::Bytes) {
    let att = {
        let mut st = session.state.lock().unwrap();
        st.append(&data);
        if st.attachment.is_some() {
            st.last_activity = now_instant();
        }
        st.attachment.clone()
    };
    if let Some(att) = att {
        if att.alive.load(Ordering::Acquire) {
            if att.out_tx.try_send(OutMsg::Binary(data)).is_err() {
                att.alive.store(false, Ordering::Release);
            }
        }
    }
}

async fn finish_pump(session: &Arc<Session>) {
    let att = {
        let mut st = session.state.lock().unwrap();
        st.lifecycle = Lifecycle::Closed;
        st.closed_at = Some(now_instant());
        st.attachment.clone()
    };
    if let Some(att) = att {
        if att.alive.load(Ordering::Acquire) {
            let _ = att.out_tx.try_send(OutMsg::Text("{\"t\":\"exit\"}".to_string()));
            let _ = att.out_tx.try_send(OutMsg::Close(None));
        }
    }
    let _ = session.closed_tx.send(true);
}

async fn pump_local(
    session: Arc<Session>,
    mut stop_rx: watch::Receiver<bool>,
    mut out_rx: mpsc::Receiver<bytes::Bytes>,
) {
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    let mut last_cwd = Instant::now() - Duration::from_secs(1);
    loop {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() { return; }
            }
            chunk = out_rx.recv() => {
                match chunk {
                    Some(data) => {
                        emit_output(&session, data);
                        if last_cwd.elapsed() >= Duration::from_millis(100) {
                            last_cwd = Instant::now();
                            refresh_cwd(&session, false).await;
                        }
                    }
                    None => {
                        finish_pump(&session).await;
                        return;
                    }
                }
            }
            _ = ticker.tick() => {
                refresh_cwd(&session, false).await;
            }
        }
    }
}

async fn pump_remote(
    session: Arc<Session>,
    mut stop_rx: watch::Receiver<bool>,
    remote: Arc<RemoteConn>,
    mut read_half: russh::ChannelReadHalf,
) {
    let initial = remote.take_initial_output();
    if !initial.is_empty() {
        emit_output(&session, bytes::Bytes::from(initial));
    }
    let mut ticker = tokio::time::interval(Duration::from_millis(1000));
    loop {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => {
                if *stop_rx.borrow() { return; }
            }
            msg = read_half.wait() => {
                match msg {
                    Some(ChannelMsg::Data { data }) => emit_output(&session, data),
                    Some(ChannelMsg::ExtendedData { data, .. }) => emit_output(&session, data),
                    Some(ChannelMsg::Close) | Some(ChannelMsg::Eof) | None => {
                        finish_pump(&session).await;
                        return;
                    }
                    _ => {}
                }
            }
            _ = ticker.tick() => {
                refresh_cwd(&session, false).await;
            }
        }
    }
}

fn relative_cwd(abs_raw: &str) -> Option<String> {
    let abs = abs_raw.trim_end_matches('/');
    if abs.is_empty() {
        return Some(String::new());
    }
    if let Some(rest) = abs.strip_prefix('/') {
        Some(rest.to_string())
    } else {
        None
    }
}

fn cwd_msg(abs: &str) -> Option<String> {
    let rel = relative_cwd(abs)?;
    Some(serde_json::json!({"t": "cwd", "path": rel}).to_string())
}

pub async fn refresh_cwd(session: &Arc<Session>, force: bool) {
    let abs = if let Some(remote) = &session.remote {
        match remote.refresh_cwd().await {
            Some(p) => p,
            None => return,
        }
    } else {
        let pid = match session.local.as_ref().and_then(|l| l.pid) {
            Some(p) => p,
            None => return,
        };
        match pty::read_proc_cwd(pid) {
            Some(p) => p,
            None => return,
        }
    };
    if !abs.starts_with('/') {
        return;
    }
    let att = {
        let mut st = session.state.lock().unwrap();
        let changed = !st.cwd_valid || st.cwd != abs;
        if changed {
            st.cwd = abs.clone();
            st.cwd_valid = true;
        }
        if !changed && !force {
            return;
        }
        st.attachment.clone()
    };
    if let Some(att) = att {
        if att.alive.load(Ordering::Acquire) {
            if let Some(msg) = cwd_msg(&abs) {
                if att.out_tx.try_send(OutMsg::Text(msg)).is_err() {
                    att.alive.store(false, Ordering::Release);
                }
            }
        }
    }
}

async fn kill_local(session: &Session) {
    if let Some(local) = &session.local {
        if let Some(pid) = local.pid {
            #[cfg(unix)]
            {
                pty::kill_session_children(pid);
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGHUP);
                    libc::kill(pid as i32, libc::SIGHUP);
                    libc::kill(-(pid as i32), libc::SIGTERM);
                    libc::kill(pid as i32, libc::SIGTERM);
                }
            }
            #[cfg(windows)]
            {
                pty::kill_process_tree(pid);
            }
        }
        let child = local.child.lock().unwrap().take();
        if let Some(mut child) = child {
            let _ = child.kill();
            tokio::task::spawn_blocking(move || {
                let _ = child.wait();
            });
        }
        let _ = local.master.lock().unwrap().take();
    }
}

async fn stop_session_async(session: Arc<Session>) {
    {
        let mut st = session.state.lock().unwrap();
        if let Some(att) = st.attachment.take() {
            att.alive.store(false, Ordering::Release);
            let _ = att.out_tx.try_send(OutMsg::Close(None));
        }
        if st.lifecycle == Lifecycle::Active {
            st.lifecycle = Lifecycle::Closing;
        }
    }
    let _ = session.stop_tx.send(true);
    kill_local(&session).await;
    if let Some(remote) = &session.remote {
        remote.close().await;
    }
    {
        let mut tasks = session.tasks.lock().unwrap();
        for h in tasks.drain(..) {
            h.abort();
        }
    }
    let _ = session.closed_tx.send(true);
    eprintln!("会话回收 sid={} pid={}", &session.hex_id()[..8], -1);
}
