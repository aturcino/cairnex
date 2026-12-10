//! Authentication, role checks, and the failure rate limit (SPEC-005 §2, §4-§9).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use crate::audit::{Audit, Event};
use crate::clock;
use crate::keys::{self, Role};

/// Failed attempts allowed per peer per window before 429 (SPEC-005 §6).
const MAX_FAILURES: u32 = 10;
const WINDOW: Duration = Duration::from_secs(60);
/// Most peers tracked at once; the table never grows past this.
const MAX_PEERS: usize = 10_000;

/// What a caller wants to do. Every endpoint maps to exactly one action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Ingest,
    Query,
    ManageKeys,
    ReadAudit,
}

/// The single place that decides what a role may do (SPEC-005 §2).
pub fn authorize(role: Role, action: Action) -> bool {
    match action {
        Action::Ingest => matches!(role, Role::Ingest | Role::Admin),
        Action::Query => matches!(role, Role::Read | Role::Admin),
        Action::ManageKeys | Action::ReadAudit => role == Role::Admin,
    }
}

impl Action {
    fn name(self) -> &'static str {
        match self {
            Action::Ingest => "ingest",
            Action::Query => "query",
            Action::ManageKeys => "manage keys",
            Action::ReadAudit => "read audit",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    /// Key name, or `-` when auth is off.
    pub name: String,
    pub role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// HTTP 401 / gRPC UNAUTHENTICATED. Reveals nothing about which keys exist.
    Unauthenticated,
    /// HTTP 403 / gRPC PERMISSION_DENIED.
    Forbidden,
    /// HTTP 429 / gRPC RESOURCE_EXHAUSTED.
    RateLimited,
    /// HTTP 503 / gRPC UNAVAILABLE: the audit log cannot be written (SPEC-005 §23).
    AuditDown,
}

struct Loaded {
    name: String,
    role: Role,
    /// `None` when the stored hash is malformed: the key counts but never matches.
    hash: Option<[u8; 32]>,
    expires: Option<u64>,
    revoked: bool,
}

pub struct Security {
    data_dir: PathBuf,
    bootstrap: Option<[u8; 32]>,
    stored: RwLock<Vec<Loaded>>,
    limiter: Mutex<Limiter>,
    pub audit: Arc<Audit>,
}

impl Security {
    /// `bootstrap` is the `--api-key` value: an in-memory admin key (§7).
    pub fn new(
        data_dir: PathBuf,
        bootstrap: Option<&str>,
        audit: Arc<Audit>,
    ) -> Result<Arc<Self>, String> {
        let sec = Arc::new(Security {
            data_dir,
            bootstrap: bootstrap.map(|k| keys::sha256(k.as_bytes())),
            stored: RwLock::new(Vec::new()),
            limiter: Mutex::new(Limiter::new(MAX_PEERS, MAX_FAILURES, WINDOW)),
            audit,
        });
        let records = keys::load(&sec.data_dir)?;
        sec.install(records);
        Ok(sec)
    }

    fn install(&self, records: Vec<keys::KeyRecord>) {
        let loaded = records
            .into_iter()
            .map(|r| Loaded {
                hash: keys::unhex(&r.hash),
                name: r.name,
                role: r.role,
                expires: r.expires,
                revoked: r.revoked.is_some(),
            })
            .collect();
        *self.stored.write().unwrap_or_else(|e| e.into_inner()) = loaded;
    }

    /// Re-read `keys.json`. On a read error the previous keys stay in force.
    pub fn reload(&self) {
        match keys::load(&self.data_dir) {
            Ok(records) => self.install(records),
            Err(e) => eprintln!("cairnex: keeping previous keys: {e}"),
        }
    }

    /// Auth is required once any key exists (bootstrap or stored, even if
    /// revoked or expired), so creating a key never leaves a hole (§9).
    pub fn required(&self) -> bool {
        self.bootstrap.is_some()
            || !self
                .stored
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// Authenticate and authorize one request. Audit events for failures are
    /// written here; the caller turns a `Denied` into a protocol response.
    pub fn check(
        &self,
        presented: Option<&str>,
        peer: Option<IpAddr>,
        action: Action,
    ) -> Result<Identity, Denied> {
        if !self.required() {
            return Ok(Identity {
                name: "-".into(),
                role: Role::Admin,
            });
        }
        let ip = peer.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
        let peer_s = peer.map_or_else(|| "-".to_string(), |p| p.to_string());
        if self.limiter().blocked(ip, Instant::now()) {
            return Err(Denied::RateLimited);
        }
        let identity = match presented.and_then(|k| self.lookup(k)) {
            Some(Found::Valid(id)) => id,
            Some(Found::Expired(name)) => {
                return Err(self.fail(ip, "key_expired_use", &name, &peer_s, "expired key used"))
            }
            Some(Found::Revoked(name)) => {
                return Err(self.fail(ip, "auth_failure", &name, &peer_s, "revoked key used"))
            }
            None => {
                let why = if presented.is_none() {
                    "no key presented"
                } else {
                    "unknown key"
                };
                return Err(self.fail(ip, "auth_failure", "-", &peer_s, why));
            }
        };
        if !authorize(identity.role, action) {
            self.audit.note(&Event {
                event: "authz_denied",
                key: &identity.name,
                peer: &peer_s,
                outcome: "denied",
                detail: &format!("role {} may not {}", identity.role.as_str(), action.name()),
            });
            return Err(Denied::Forbidden);
        }
        Ok(identity)
    }

    fn fail(&self, ip: IpAddr, event: &str, key: &str, peer: &str, detail: &str) -> Denied {
        self.limiter().failure(ip, Instant::now());
        self.audit.note(&Event {
            event,
            key,
            peer,
            outcome: "denied",
            detail,
        });
        Denied::Unauthenticated
    }

    fn limiter(&self) -> std::sync::MutexGuard<'_, Limiter> {
        self.limiter.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Compare against every key without stopping early; each comparison is
    /// constant-time (§4).
    fn lookup(&self, presented: &str) -> Option<Found> {
        let hash = keys::sha256(presented.as_bytes());
        let same = |a: &[u8; 32]| ct_eq(a, &hash);
        let mut found = self.bootstrap.as_ref().filter(|b| same(b)).map(|_| {
            Found::Valid(Identity {
                name: "bootstrap".into(),
                role: Role::Admin,
            })
        });
        let now = clock::now_ms();
        for k in self.stored.read().unwrap_or_else(|e| e.into_inner()).iter() {
            if found.is_none() && k.hash.as_ref().is_some_and(same) {
                found = Some(if k.revoked {
                    Found::Revoked(k.name.clone())
                } else if k.expires.is_some_and(|e| e <= now) {
                    Found::Expired(k.name.clone())
                } else {
                    Found::Valid(Identity {
                        name: k.name.clone(),
                        role: k.role,
                    })
                });
            }
        }
        found
    }
}

/// Constant-time equality for two hashes (SPEC-005 §4).
fn ct_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

enum Found {
    Valid(Identity),
    Expired(String),
    Revoked(String),
}

/// Failure counts per peer in a fixed-size table (SPEC-005 §6).
pub struct Limiter {
    cap: usize,
    max_failures: u32,
    window: Duration,
    peers: HashMap<IpAddr, (Instant, u32)>,
}

impl Limiter {
    pub fn new(cap: usize, max_failures: u32, window: Duration) -> Self {
        Limiter {
            cap,
            max_failures,
            window,
            peers: HashMap::new(),
        }
    }

    pub fn blocked(&self, ip: IpAddr, now: Instant) -> bool {
        self.peers.get(&ip).is_some_and(|(start, n)| {
            now.duration_since(*start) < self.window && *n >= self.max_failures
        })
    }

    pub fn failure(&mut self, ip: IpAddr, now: Instant) {
        if !self.peers.contains_key(&ip) && self.peers.len() >= self.cap {
            let window = self.window;
            self.peers
                .retain(|_, (start, _)| now.duration_since(*start) < window);
            if self.peers.len() >= self.cap {
                // Still full of live entries: drop the oldest window.
                if let Some(oldest) = self
                    .peers
                    .iter()
                    .min_by_key(|(_, (start, _))| *start)
                    .map(|(ip, _)| *ip)
                {
                    self.peers.remove(&oldest);
                }
            }
        }
        let e = self.peers.entry(ip).or_insert((now, 0));
        if now.duration_since(e.0) >= self.window {
            *e = (now, 0);
        }
        e.1 += 1;
    }

    pub fn len(&self) -> usize {
        self.peers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.peers.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_match_the_spec_for_every_action() {
        use Action::*;
        let table = [
            (Role::Ingest, [true, false, false, false]),
            (Role::Read, [false, true, false, false]),
            (Role::Admin, [true, true, true, true]),
        ];
        for (role, want) in table {
            let got = [Ingest, Query, ManageKeys, ReadAudit].map(|a| authorize(role, a));
            assert_eq!(got, want, "{role:?}");
        }
    }

    #[test]
    fn limiter_trips_expires_and_stays_under_its_cap() {
        let mut l = Limiter::new(100, 3, Duration::from_secs(60));
        let t0 = Instant::now();
        let ip = |n: u32| IpAddr::V4(Ipv4Addr::from(n));
        for _ in 0..3 {
            assert!(!l.blocked(ip(1), t0));
            l.failure(ip(1), t0);
        }
        assert!(l.blocked(ip(1), t0));
        assert!(!l.blocked(ip(2), t0));
        assert!(!l.blocked(ip(1), t0 + Duration::from_secs(61)));
        // A flood of distinct peers cannot grow the table.
        for n in 0..10_000 {
            l.failure(ip(n), t0);
            assert!(l.len() <= 100);
        }
    }

    #[test]
    fn auth_off_until_a_key_exists_then_checks_roles() {
        let dir = std::env::temp_dir().join(format!("cairnex-auth-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let audit = Audit::open(&dir);
        let sec = Security::new(dir.clone(), None, audit).unwrap();
        assert!(!sec.required());
        assert!(sec.check(None, None, Action::Query).is_ok());
        let k = keys::generate("r", Role::Read, None).unwrap();
        keys::add(&dir, k.record).unwrap();
        sec.reload();
        assert!(sec.required());
        assert_eq!(
            sec.check(None, None, Action::Query),
            Err(Denied::Unauthenticated)
        );
        assert!(sec.check(Some(&k.secret), None, Action::Query).is_ok());
        assert_eq!(
            sec.check(Some(&k.secret), None, Action::Ingest),
            Err(Denied::Forbidden)
        );
        keys::mark_revoked(&dir, "r").unwrap();
        sec.reload();
        assert_eq!(
            sec.check(Some(&k.secret), None, Action::Query),
            Err(Denied::Unauthenticated)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
