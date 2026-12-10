//! Named API keys stored as hashes in `<data-dir>/keys.json` (SPEC-005 §1-§3, §10).

use std::path::{Path, PathBuf};
use std::time::Duration;

use ring::digest;
use serde::{Deserialize, Serialize};

use crate::clock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Ingest,
    Read,
    Admin,
}

impl Role {
    pub fn parse(s: &str) -> Result<Role, String> {
        match s {
            "ingest" => Ok(Role::Ingest),
            "read" => Ok(Role::Read),
            "admin" => Ok(Role::Admin),
            other => Err(format!(
                "unknown role '{other}' (use ingest, read, or admin)"
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Role::Ingest => "ingest",
            Role::Read => "read",
            Role::Admin => "admin",
        }
    }
}

/// One stored key. Holds the SHA-256 of the secret, never the secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyRecord {
    pub name: String,
    pub role: Role,
    pub hash: String,
    /// Unix milliseconds.
    pub created: u64,
    pub expires: Option<u64>,
    pub revoked: Option<u64>,
}

#[derive(Default, Serialize, Deserialize)]
struct KeyFile {
    keys: Vec<KeyRecord>,
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let d = digest::digest(&digest::SHA256, data);
    let mut out = [0u8; 32];
    out.copy_from_slice(d.as_ref());
    out
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join("keys.json")
}

/// All stored keys; a missing file means none.
pub fn load(data_dir: &Path) -> Result<Vec<KeyRecord>, String> {
    let p = path(data_dir);
    match std::fs::read(&p) {
        Ok(bytes) => serde_json::from_slice::<KeyFile>(&bytes)
            .map(|f| f.keys)
            .map_err(|e| format!("{} is not valid: {e}", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", p.display())),
    }
}

/// Write atomically (temp file then rename), owner-only where supported.
fn save(data_dir: &Path, keys: Vec<KeyRecord>) -> Result<(), String> {
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("cannot create {}: {e}", data_dir.display()))?;
    let p = path(data_dir);
    let tmp = data_dir.join("keys.json.tmp");
    let bytes = serde_json::to_vec_pretty(&KeyFile { keys }).map_err(|e| e.to_string())?;
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &p)
    };
    write().map_err(|e| format!("cannot write {}: {e}", p.display()))
}

/// A key prepared for storage, with the one-time secret.
pub struct NewKey {
    pub secret: String,
    pub record: KeyRecord,
}

pub fn generate(name: &str, role: Role, expires: Option<Duration>) -> Result<NewKey, String> {
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_graphic()) {
        return Err("key names are 1-64 printable characters without spaces".into());
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).map_err(|e| format!("cannot generate a key: {e}"))?;
    let secret = hex(&raw);
    let now = clock::now_ms();
    Ok(NewKey {
        record: KeyRecord {
            name: name.into(),
            role,
            hash: hex(&sha256(secret.as_bytes())),
            created: now,
            expires: expires.map(|d| now + d.as_millis() as u64),
            revoked: None,
        },
        secret,
    })
}

pub fn add(data_dir: &Path, record: KeyRecord) -> Result<(), String> {
    let mut keys = load(data_dir)?;
    if keys.iter().any(|k| k.name == record.name) {
        return Err(format!("a key named '{}' already exists", record.name));
    }
    keys.push(record);
    save(data_dir, keys)
}

pub fn mark_revoked(data_dir: &Path, name: &str) -> Result<(), String> {
    let mut keys = load(data_dir)?;
    let key = keys
        .iter_mut()
        .find(|k| k.name == name)
        .ok_or_else(|| format!("no key named '{name}'"))?;
    if key.revoked.is_none() {
        key.revoked = Some(clock::now_ms());
    }
    save(data_dir, keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_round_trip_and_files_hold_no_secret() {
        let dir = std::env::temp_dir().join(format!("cairnex-keys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let k = generate("ci", Role::Read, None).unwrap();
        add(&dir, k.record.clone()).unwrap();
        assert!(add(&dir, k.record.clone()).is_err());
        let text = std::fs::read_to_string(path(&dir)).unwrap();
        assert!(!text.contains(&k.secret) && text.contains("\"read\""));
        assert_eq!(unhex(&k.record.hash), Some(sha256(k.secret.as_bytes())));
        mark_revoked(&dir, "ci").unwrap();
        assert!(load(&dir).unwrap()[0].revoked.is_some());
        assert!(mark_revoked(&dir, "nope").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_names_are_rejected() {
        assert!(generate("", Role::Admin, None).is_err());
        assert!(generate("has space", Role::Admin, None).is_err());
    }
}
