//! Offline commands: `keys`, `audit verify`, `tls self-signed` (SPEC-005 §10, §18, §22).

use std::path::PathBuf;

use crate::audit::{self, Audit, Event};
use crate::config::parse_duration;
use crate::keys::{self, Role};
use crate::{clock, tls};

/// `Some(result)` when `args` is one of these commands, `None` otherwise.
/// `Ok` is text for stdout; `Err` is the message for stderr (exit 1).
pub fn run(args: &[String]) -> Option<Result<String, String>> {
    let first = args.first()?.as_str();
    let rest = &args[1..];
    Some(match (first, rest.first().map(String::as_str)) {
        ("keys", Some("create")) => keys_create(&rest[1..]),
        ("keys", Some("list")) => keys_list(&rest[1..]),
        ("keys", Some("revoke")) => keys_revoke(&rest[1..]),
        ("audit", Some("verify")) => audit_verify(&rest[1..]),
        ("tls", Some("self-signed")) => tls_self_signed(&rest[1..]),
        ("keys" | "audit" | "tls", _) => Err(format!(
            "unknown or missing subcommand for `cairnex {first}` (try --help)"
        )),
        _ => return None,
    })
}

/// Flags and positionals of one subcommand.
struct Args {
    flags: Vec<(String, String)>,
    positional: Vec<String>,
}

impl Args {
    fn parse(args: &[String], known: &[&str]) -> Result<Args, String> {
        let mut out = Args {
            flags: Vec::new(),
            positional: Vec::new(),
        };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            if a.starts_with("--") {
                if !known.contains(&a.as_str()) {
                    return Err(format!("unknown option '{a}' (try --help)"));
                }
                let v = it.next().ok_or_else(|| format!("missing value for {a}"))?;
                out.flags.push((a.clone(), v.clone()));
            } else {
                out.positional.push(a.clone());
            }
        }
        Ok(out)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.flags
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    fn data_dir(&self) -> PathBuf {
        PathBuf::from(self.get("--data-dir").unwrap_or("./data"))
    }
}

/// Key management fails closed: if the audit log cannot record it, it does
/// not happen (SPEC-005 §23).
fn audit_first(dir: &std::path::Path, event: &str, detail: &str) -> Result<(), String> {
    Audit::open(dir)
        .record(&Event {
            event,
            key: "-",
            peer: "cli",
            outcome: "ok",
            detail,
        })
        .map_err(|e| format!("refusing to continue: the audit log is not writable ({e})"))
}

fn keys_create(args: &[String]) -> Result<String, String> {
    let a = Args::parse(args, &["--name", "--role", "--expires", "--data-dir"])?;
    let name = a.get("--name").ok_or("missing --name")?;
    let role = Role::parse(a.get("--role").ok_or("missing --role")?)?;
    let expires = a.get("--expires").map(parse_duration).transpose()?;
    let dir = a.data_dir();
    if keys::load(&dir)?.iter().any(|k| k.name == name) {
        return Err(format!("a key named '{name}' already exists"));
    }
    let new = keys::generate(name, role, expires)?;
    audit_first(
        &dir,
        "key_created",
        &format!("name={name} role={}", role.as_str()),
    )?;
    keys::add(&dir, new.record.clone())?;
    eprintln!("Store this secret now. It is shown once and cannot be recovered.");
    Ok(format!(
        "name: {name}\nrole: {}\nsecret: {}",
        role.as_str(),
        new.secret
    ))
}

fn keys_list(args: &[String]) -> Result<String, String> {
    let a = Args::parse(args, &["--data-dir"])?;
    let list = keys::load(&a.data_dir())?;
    let ts = |ms: Option<u64>| ms.map_or("-".to_string(), clock::rfc3339);
    let mut out = String::from("name role created expires revoked");
    for k in list {
        out.push_str(&format!(
            "\n{} {} {} {} {}",
            k.name,
            k.role.as_str(),
            clock::rfc3339(k.created),
            ts(k.expires),
            ts(k.revoked)
        ));
    }
    Ok(out)
}

fn keys_revoke(args: &[String]) -> Result<String, String> {
    let a = Args::parse(args, &["--data-dir"])?;
    let name = a
        .positional
        .first()
        .ok_or("usage: cairnex keys revoke <name>")?;
    let dir = a.data_dir();
    if !keys::load(&dir)?.iter().any(|k| &k.name == name) {
        return Err(format!("no key named '{name}'"));
    }
    audit_first(&dir, "key_revoked", &format!("name={name}"))?;
    keys::mark_revoked(&dir, name)?;
    Ok(format!(
        "revoked '{name}' (a running server stops accepting it within 5 seconds)"
    ))
}

fn audit_verify(args: &[String]) -> Result<String, String> {
    let a = Args::parse(args, &["--data-dir"])?;
    let n = audit::verify(&a.data_dir())?;
    Ok(format!("audit log OK: {n} entries, chain intact"))
}

fn tls_self_signed(args: &[String]) -> Result<String, String> {
    let a = Args::parse(args, &["--out"])?;
    let out = a.get("--out").ok_or("missing --out <dir>")?;
    tls::self_signed(std::path::Path::new(out))
}
