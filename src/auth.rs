//! 登录会话：密码登录 -> 随机 session id -> HttpOnly Cookie。
//! 会话只存在内存里，容量固定 256 个；票据一次性、30 秒有效。
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use subtle::ConstantTimeEq;

pub const COOKIE_NAME: &str = "my_tty_session";
pub const MAX_SESSIONS: usize = 256;
pub const MAX_TICKETS: usize = 32;
pub const TICKET_TTL: Duration = Duration::from_secs(30);

fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

fn hex_encode(bytes: &[u8; 16]) -> String {
    crate::util::hex_lower(bytes)
}

fn parse_cookie_id(value: &str) -> Option<[u8; 16]> {
    crate::util::parse_hex_16(value)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.ct_eq(b).into()
}

#[derive(Clone)]
struct StoredSession {
    id: [u8; 16],
    expires: Duration,
    last_seen: Duration,
    used: bool,
}

impl Default for StoredSession {
    fn default() -> Self {
        Self { id: [0; 16], expires: Duration::ZERO, last_seen: Duration::ZERO, used: false }
    }
}

#[derive(Clone)]
struct StoredTicket {
    id: [u8; 16],
    session: [u8; 16],
    expires: Duration,
    used: bool,
}

impl Default for StoredTicket {
    fn default() -> Self {
        Self { id: [0; 16], session: [0; 16], expires: Duration::ZERO, used: false }
    }
}

pub struct Login {
    pub cookie: String,
    pub expires_at_s: i64,
}

pub struct Auth {
    password_hash: [u8; 32],
    ttl_days: u32,
    idle_hours: u32,
    inner: std::sync::Mutex<AuthInner>,
}

struct AuthInner {
    sessions: Vec<StoredSession>,
    tickets: Vec<StoredTicket>,
}

impl Auth {
    pub fn new(password: &str, ttl_days: u32, idle_hours: u32) -> Self {
        let mut h = Sha256::new();
        h.update(password.as_bytes());
        let hash: [u8; 32] = h.finalize().into();
        Self {
            password_hash: hash,
            ttl_days,
            idle_hours,
            inner: std::sync::Mutex::new(AuthInner {
                sessions: vec![StoredSession::default(); MAX_SESSIONS],
                tickets: vec![StoredTicket::default(); MAX_TICKETS],
            }),
        }
    }

    fn ttl(&self) -> Duration {
        Duration::from_secs(self.ttl_days as u64 * 86400)
    }

    fn idle_limit(&self) -> Option<Duration> {
        if self.idle_hours == 0 {
            None
        } else {
            Some(Duration::from_secs(self.idle_hours as u64 * 3600))
        }
    }

    pub fn login(&self, candidate: &str) -> Option<Login> {
        let mut h = Sha256::new();
        h.update(candidate.as_bytes());
        let digest: [u8; 32] = h.finalize().into();
        if !constant_time_eq(&digest, &self.password_hash) {
            return None;
        }
        let now = now();
        let ttl = self.ttl();
        let mut inner = self.inner.lock().unwrap();
        let mut slot = 0usize;
        let mut lru = Duration::MAX;
        for (i, s) in inner.sessions.iter().enumerate() {
            if !s.used || s.expires <= now {
                slot = i;
                break;
            }
            if s.last_seen < lru {
                lru = s.last_seen;
                slot = i;
            }
        }
        let id: [u8; 16] = crate::util::random_bytes();
        inner.sessions[slot] = StoredSession {
            id,
            expires: now + ttl,
            last_seen: now,
            used: true,
        };
        let now_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let expires_at_s = now_s + self.ttl_days as i64 * 86400;
        Some(Login { cookie: hex_encode(&id), expires_at_s })
    }

    fn session_valid_locked(inner: &AuthInner, raw: &[u8; 16], now: Duration, idle_limit: Option<Duration>) -> bool {
        for s in &inner.sessions {
            if s.used && constant_time_eq(&s.id, raw) {
                if s.expires <= now {
                    return false;
                }
                if let Some(limit) = idle_limit {
                    if now.saturating_sub(s.last_seen) > limit {
                        return false;
                    }
                }
                return true;
            }
        }
        false
    }

    pub fn validate_id(&self, cookie_value: &str) -> Option<[u8; 16]> {
        let raw = parse_cookie_id(cookie_value)?;
        let now = now();
        let idle_limit = self.idle_limit();
        let mut inner = self.inner.lock().unwrap();
        for s in inner.sessions.iter_mut() {
            if s.used && constant_time_eq(&s.id, &raw) {
                if s.expires <= now {
                    s.used = false;
                    return None;
                }
                if let Some(limit) = idle_limit {
                    if now.saturating_sub(s.last_seen) > limit {
                        s.used = false;
                        return None;
                    }
                }
                s.last_seen = now;
                return Some(raw);
            }
        }
        None
    }

    pub fn session_valid(&self, raw: &[u8; 16]) -> bool {
        let now = now();
        let idle = self.idle_limit();
        let inner = self.inner.lock().unwrap();
        Self::session_valid_locked(&inner, raw, now, idle)
    }

    pub fn issue_ticket(&self, session: [u8; 16]) -> Option<String> {
        let now = now();
        let idle = self.idle_limit();
        let mut inner = self.inner.lock().unwrap();
        if !Self::session_valid_locked(&inner, &session, now, idle) {
            return None;
        }
        let mut slot = 0usize;
        let mut oldest = Duration::MAX;
        for (i, t) in inner.tickets.iter().enumerate() {
            if !t.used || t.expires <= now {
                slot = i;
                break;
            }
            if t.expires < oldest {
                oldest = t.expires;
                slot = i;
            }
        }
        let id: [u8; 16] = crate::util::random_bytes();
        inner.tickets[slot] = StoredTicket {
            id,
            session,
            expires: now + TICKET_TTL,
            used: true,
        };
        Some(hex_encode(&id))
    }

    pub fn consume_ticket(&self, value: &str) -> Option<[u8; 16]> {
        let raw = parse_cookie_id(value)?;
        let now = now();
        let idle = self.idle_limit();
        let mut inner = self.inner.lock().unwrap();
        for i in 0..inner.tickets.len() {
            if !inner.tickets[i].used {
                continue;
            }
            if inner.tickets[i].expires <= now {
                inner.tickets[i].used = false;
                continue;
            }
            if constant_time_eq(&inner.tickets[i].id, &raw) {
                let bound = inner.tickets[i].session;
                inner.tickets[i].used = false;
                return if Self::session_valid_locked(&inner, &bound, now, idle) {
                    Some(bound)
                } else {
                    None
                };
            }
        }
        None
    }

    pub fn logout(&self, cookie_value: &str) -> Option<[u8; 16]> {
        let raw = parse_cookie_id(cookie_value)?;
        let mut inner = self.inner.lock().unwrap();
        for s in inner.sessions.iter_mut() {
            if s.used && constant_time_eq(&s.id, &raw) {
                s.used = false;
                s.expires = Duration::ZERO;
                return Some(raw);
            }
        }
        None
    }

    pub fn sweep(&self) {
        let now = now();
        let idle = self.idle_limit();
        let mut inner = self.inner.lock().unwrap();
        for s in inner.sessions.iter_mut() {
            if !s.used {
                continue;
            }
            if s.expires <= now {
                s.used = false;
                continue;
            }
            if let Some(limit) = idle {
                if now.saturating_sub(s.last_seen) > limit {
                    s.used = false;
                }
            }
        }
        for t in inner.tickets.iter_mut() {
            if t.used && t.expires <= now {
                t.used = false;
            }
        }
    }
}

/// Extract the session cookie value from Cookie headers.
pub fn cookie_from_headers(headers: &axum::http::HeaderMap) -> Option<String> {
    for val in headers.get_all(axum::http::header::COOKIE).iter() {
        let Ok(text) = val.to_str() else { continue };
        for part in text.split(';') {
            let trimmed = part.trim();
            let Some(eq) = trimmed.find('=') else { continue };
            let name = trimmed[..eq].trim();
            if name == COOKIE_NAME {
                return Some(trimmed[eq + 1..].trim().to_string());
            }
        }
    }
    None
}

pub fn set_cookie_value(value: Option<&str>, max_age_seconds: i64, secure: bool) -> String {
    let tail = if secure {
        "; Path=/; HttpOnly; SameSite=Strict; Secure"
    } else {
        "; Path=/; HttpOnly; SameSite=Strict"
    };
    match value {
        Some(v) => format!("{COOKIE_NAME}={v}; Max-Age={max_age_seconds}{tail}"),
        None => format!("{COOKIE_NAME}=; Max-Age=0{tail}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_validate_logout() {
        let auth = Auth::new("correct horse", 7, 24);
        assert!(auth.login("wrong").is_none());
        let login = auth.login("correct horse").unwrap();
        let raw = parse_cookie_id(&login.cookie).unwrap();
        assert_eq!(auth.validate_id(&login.cookie), Some(raw));
        assert!(auth.session_valid(&raw));
        assert!(auth.logout(&login.cookie).is_some());
        assert!(auth.validate_id(&login.cookie).is_none());
        assert!(!auth.session_valid(&raw));
    }

    #[test]
    fn ticket_is_one_time_and_session_bound() {
        let auth = Auth::new("pw", 7, 24);
        let login = auth.login("pw").unwrap();
        let session = parse_cookie_id(&login.cookie).unwrap();
        let ticket = auth.issue_ticket(session).unwrap();
        assert_eq!(auth.consume_ticket(&ticket), Some(session));
        assert_eq!(auth.consume_ticket(&ticket), None);
        let next = auth.issue_ticket(session).unwrap();
        auth.logout(&login.cookie);
        assert_eq!(auth.consume_ticket(&next), None);
        assert!(auth.issue_ticket(session).is_none());
    }

    #[test]
    fn cookie_header_parsing() {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            axum::http::header::COOKIE,
            "other=1; my_tty_session = abc123; theme=dark".parse().unwrap(),
        );
        assert_eq!(cookie_from_headers(&headers), Some("abc123".to_string()));
        assert!(set_cookie_value(Some("v"), 60, true).contains("Secure"));
        assert!(set_cookie_value(None, 0, false).contains("Max-Age=0"));
    }
}
