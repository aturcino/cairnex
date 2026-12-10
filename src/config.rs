//! Command-line configuration. Hand-rolled to avoid a CLI framework dependency.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

pub const HELP: &str = "\
cairnex - lightweight, open source observability

USAGE:
    cairnex [OPTIONS]
    cairnex dev [--demo] [OPTIONS]    Try it on a laptop: localhost only, data in ./cairnex-data

OPTIONS:
    --listen <addr>            HTTP address: OTLP/HTTP, query API, UI [127.0.0.1:4318]
    --grpc-listen <addr>       OTLP/gRPC address                      [127.0.0.1:4317]
    --data-dir <path>          Data directory                         [./data]
    --api-key <key>            Bootstrap admin key (or set CAIRNEX_API_KEY); see `cairnex keys`
    --tls-cert <pem>           Serve HTTP and gRPC over TLS (or CAIRNEX_TLS_CERT)
    --tls-key <pem>            Private key for --tls-cert (or CAIRNEX_TLS_KEY)
    --audit-retention <dur>    Keep audit log files this long         [90d]
    --retention <dur>          Keep data this long, e.g. 30s, 10m, 7d [7d]
    --max-disk <size>          Refuse new data above this, e.g. 10GB  [10GB]
    --max-inflight <size>      Memory cap for in-flight ingest        [64MB]
    --query-memory <size>      Memory cap per query                   [128MB]
    --query-max-rows <n>       Max rows per query page                [10000]
    --flush-interval <dur>     WAL fsync window (max data loss)       [1s]
    --segment-rows <n>         Roll a segment after this many records [50000]
    --segment-interval <dur>   ...or after this long                  [60s]
    --demo                     (dev only) Seed sample logs, traces, and metrics
    -h, --help                 Print this help
    -V, --version              Print the version

SECURITY COMMANDS (offline, they work on --data-dir [./data]):
    cairnex keys create --name <n> --role <ingest|read|admin> [--expires <dur>]
    cairnex keys list
    cairnex keys revoke <name>
    cairnex audit verify               Check the audit log's hash chain
    cairnex tls self-signed --out <dir>   Local-only test certificate

Binding to a non-loopback address requires an API key (--api-key or a key made
with `cairnex keys create`). With CAIRNEX_DEV=1 and no key, a random admin key
is generated and printed once (used by the Docker image). Once any key exists,
every request needs one, on loopback too.
";

#[derive(Debug, Clone)]
pub struct Config {
    pub http_addr: SocketAddr,
    pub grpc_addr: SocketAddr,
    pub data_dir: PathBuf,
    pub api_key: Option<String>,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
    pub audit_retention: Duration,
    pub retention: Duration,
    pub max_disk_bytes: u64,
    pub max_inflight_bytes: usize,
    pub query_memory_bytes: usize,
    pub query_max_rows: usize,
    pub flush_interval: Duration,
    pub segment_rows: usize,
    pub segment_interval: Duration,
    /// `cairnex dev`: localhost-only, zero-config (SPEC-004 section 1).
    pub dev: bool,
    /// `cairnex dev --demo`: seed sample data (SPEC-004 section 3).
    pub demo: bool,
    /// The API key was generated because of `CAIRNEX_DEV=1` (SPEC-004 section 10).
    pub generated_key: bool,
}

/// Environment inputs to parsing, passed in so tests control them.
#[derive(Debug, Default, Clone)]
pub struct Env {
    /// `CAIRNEX_API_KEY`, used when `--api-key` is absent.
    pub api_key: Option<String>,
    /// `CAIRNEX_DEV=1`.
    pub dev: bool,
    /// `CAIRNEX_TLS_CERT` / `CAIRNEX_TLS_KEY`.
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
}

#[derive(Debug)]
pub enum Parsed {
    Run(Box<Config>),
    Help,
    Version,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            http_addr: "127.0.0.1:4318".parse().expect("valid default"),
            grpc_addr: "127.0.0.1:4317".parse().expect("valid default"),
            data_dir: PathBuf::from("./data"),
            api_key: None,
            tls_cert: None,
            tls_key: None,
            audit_retention: Duration::from_secs(90 * 86_400),
            retention: Duration::from_secs(7 * 86_400),
            max_disk_bytes: 10 << 30,
            max_inflight_bytes: 64 << 20,
            query_memory_bytes: 128 << 20,
            query_max_rows: 10_000,
            flush_interval: Duration::from_secs(1),
            segment_rows: 50_000,
            segment_interval: Duration::from_secs(60),
            dev: false,
            demo: false,
            generated_key: false,
        }
    }
}

pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: u64 = num.parse().map_err(|_| format!("invalid duration '{s}'"))?;
    let mult = match unit {
        "s" | "" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err(format!("invalid duration unit in '{s}' (use s, m, h, d)")),
    };
    Ok(Duration::from_secs(n * mult))
}

pub fn parse_size(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let split = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: u64 = num.parse().map_err(|_| format!("invalid size '{s}'"))?;
    let mult: u64 = match unit.to_ascii_uppercase().as_str() {
        "" | "B" => 1,
        "KB" | "K" => 1 << 10,
        "MB" | "M" => 1 << 20,
        "GB" | "G" => 1 << 30,
        _ => return Err(format!("invalid size unit in '{s}' (use KB, MB, GB)")),
    };
    Ok(n * mult)
}

fn parse_addr(s: &str) -> Result<SocketAddr, String> {
    s.parse()
        .map_err(|_| format!("invalid address '{s}' (expected host:port, e.g. 127.0.0.1:4318)"))
}

impl Config {
    /// Parse arguments (without the program name).
    pub fn parse<I>(args: I, env: Env) -> Result<Parsed, String>
    where
        I: IntoIterator<Item = String>,
    {
        let mut cfg = Config::default();
        let mut args = args.into_iter().peekable();
        if args.peek().map(String::as_str) == Some("dev") {
            args.next();
            cfg.dev = true;
            cfg.data_dir = PathBuf::from("./cairnex-data");
        }
        while let Some(flag) = args.next() {
            if flag == "-h" || flag == "--help" {
                return Ok(Parsed::Help);
            }
            if flag == "-V" || flag == "--version" {
                return Ok(Parsed::Version);
            }
            let mut value = || {
                args.next()
                    .ok_or_else(|| format!("missing value for {flag}"))
            };
            match flag.as_str() {
                "--listen" => cfg.http_addr = parse_addr(&value()?)?,
                "--grpc-listen" => cfg.grpc_addr = parse_addr(&value()?)?,
                "--data-dir" => cfg.data_dir = PathBuf::from(value()?),
                "--api-key" => cfg.api_key = Some(value()?),
                "--tls-cert" => cfg.tls_cert = Some(PathBuf::from(value()?)),
                "--tls-key" => cfg.tls_key = Some(PathBuf::from(value()?)),
                "--audit-retention" => cfg.audit_retention = parse_duration(&value()?)?,
                "--retention" => cfg.retention = parse_duration(&value()?)?,
                "--max-disk" => cfg.max_disk_bytes = parse_size(&value()?)?,
                "--max-inflight" => cfg.max_inflight_bytes = parse_size(&value()?)? as usize,
                "--query-memory" => cfg.query_memory_bytes = parse_size(&value()?)? as usize,
                "--query-max-rows" => {
                    cfg.query_max_rows = value()?.parse().map_err(|_| "invalid --query-max-rows")?
                }
                "--flush-interval" => cfg.flush_interval = parse_duration(&value()?)?,
                "--segment-rows" => {
                    cfg.segment_rows = value()?.parse().map_err(|_| "invalid --segment-rows")?
                }
                "--segment-interval" => cfg.segment_interval = parse_duration(&value()?)?,
                "--demo" if cfg.dev => cfg.demo = true,
                "--demo" => return Err("--demo is only available with `cairnex dev`".into()),
                other => return Err(format!("unknown option '{other}' (try --help)")),
            }
        }
        if cfg.api_key.is_none() {
            cfg.api_key = env.api_key;
        }
        if cfg.tls_cert.is_none() {
            cfg.tls_cert = env.tls_cert.filter(|v| !v.is_empty()).map(PathBuf::from);
        }
        if cfg.tls_key.is_none() {
            cfg.tls_key = env.tls_key.filter(|v| !v.is_empty()).map(PathBuf::from);
        }
        if cfg.api_key.as_deref() == Some("") {
            cfg.api_key = None;
        }
        // Docker convenience: no key on a public bind, but CAIRNEX_DEV=1, means
        // "make one up". SPEC-001 section 8 still holds: never a keyless public bind.
        if env.dev && !cfg.dev && cfg.api_key.is_none() && cfg.validate().is_err() {
            cfg.api_key = Some(random_key()?);
            cfg.generated_key = true;
        }
        cfg.validate()?;
        Ok(Parsed::Run(Box::new(cfg)))
    }

    /// SPEC-001 section 8: public binds need an API key. SPEC-004 section 1:
    /// `dev` is local only.
    pub fn validate(&self) -> Result<(), String> {
        if self.dev {
            for (name, addr) in [
                ("--listen", self.http_addr),
                ("--grpc-listen", self.grpc_addr),
            ] {
                if !addr.ip().is_loopback() {
                    return Err(format!(
                        "`cairnex dev` only listens on localhost, but {name} is {addr}; \
                         run `cairnex` with --api-key to serve other machines"
                    ));
                }
            }
        }
        match (&self.tls_cert, &self.tls_key) {
            (Some(_), None) => {
                return Err("--tls-cert needs --tls-key (the private key file) too".into())
            }
            (None, Some(_)) => {
                return Err("--tls-key needs --tls-cert (the certificate file) too".into())
            }
            _ => {}
        }
        // SPEC-005 section 8: a public bind needs at least one key, bootstrap
        // or stored. An unreadable key file counts as "has keys" (fail safe).
        let has_keys = self.api_key.is_some()
            || crate::keys::load(&self.data_dir).map_or(true, |k| !k.is_empty());
        if !has_keys {
            for (name, addr) in [
                ("--listen", self.http_addr),
                ("--grpc-listen", self.grpc_addr),
            ] {
                if !addr.ip().is_loopback() {
                    return Err(format!(
                        "refusing to listen on non-local address {addr} ({name}) without an API key; \
                         run `cairnex keys create --name <n> --role admin`, or set --api-key / CAIRNEX_API_KEY, or bind to 127.0.0.1"
                    ));
                }
            }
        }
        if self.segment_rows == 0 || self.query_max_rows == 0 {
            return Err("--segment-rows and --query-max-rows must be at least 1".into());
        }
        Ok(())
    }
}

fn random_key() -> Result<String, String> {
    let mut bytes = [0u8; 24];
    getrandom::fill(&mut bytes).map_err(|e| format!("cannot generate an API key: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Parsed, String> {
        Config::parse(args.iter().map(|s| s.to_string()), Env::default())
    }

    #[test]
    fn defaults_are_local() {
        let Ok(Parsed::Run(c)) = parse(&[]) else {
            panic!()
        };
        assert_eq!(c.http_addr.to_string(), "127.0.0.1:4318");
        assert_eq!(c.grpc_addr.to_string(), "127.0.0.1:4317");
    }

    #[test]
    fn public_bind_requires_key() {
        assert!(parse(&["--listen", "0.0.0.0:4318"]).is_err());
        assert!(parse(&["--listen", "0.0.0.0:4318", "--api-key", "k"]).is_ok());
        let env = Env {
            api_key: Some("k".into()),
            ..Env::default()
        };
        assert!(Config::parse(
            ["--grpc-listen".to_string(), "0.0.0.0:4317".to_string()],
            env
        )
        .is_ok());
    }

    #[test]
    fn dev_mode_defaults_and_limits() {
        let Ok(Parsed::Run(c)) = parse(&["dev", "--demo"]) else {
            panic!()
        };
        assert!(c.dev && c.demo);
        assert_eq!(c.data_dir, PathBuf::from("./cairnex-data"));
        assert!(parse(&["dev", "--listen", "0.0.0.0:4318"]).is_err());
        assert!(parse(&["dev", "--listen", "0.0.0.0:4318", "--api-key", "k"]).is_err());
        assert!(parse(&["--demo"]).is_err());
    }

    #[test]
    fn dev_env_generates_a_key_for_public_binds_only() {
        let env = Env {
            api_key: None,
            dev: true,
            ..Env::default()
        };
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let Ok(Parsed::Run(c)) = Config::parse(args(&["--listen", "0.0.0.0:4318"]), env.clone())
        else {
            panic!()
        };
        assert!(c.generated_key && c.api_key.as_deref().is_some_and(|k| k.len() == 48));
        // Local binds stay keyless, and without CAIRNEX_DEV a public bind still fails.
        let Ok(Parsed::Run(c)) = Config::parse(args(&[]), env) else {
            panic!()
        };
        assert!(!c.generated_key && c.api_key.is_none());
        assert!(parse(&["--listen", "0.0.0.0:4318"]).is_err());
    }

    #[test]
    fn tls_flags_come_as_a_pair_naming_the_missing_one() {
        let e = parse(&["--tls-cert", "c.pem"]).unwrap_err();
        assert!(e.contains("--tls-key"), "{e}");
        let e = parse(&["--tls-key", "k.pem"]).unwrap_err();
        assert!(e.contains("--tls-cert"), "{e}");
        assert!(parse(&["--tls-cert", "c.pem", "--tls-key", "k.pem"]).is_ok());
        let env = Env {
            tls_cert: Some("c.pem".into()),
            tls_key: Some("k.pem".into()),
            ..Env::default()
        };
        let Ok(Parsed::Run(c)) = Config::parse(std::iter::empty(), env) else {
            panic!()
        };
        assert!(c.tls_cert.is_some() && c.tls_key.is_some());
    }

    #[test]
    fn units() {
        assert_eq!(parse_duration("7d").unwrap(), Duration::from_secs(604_800));
        assert_eq!(parse_duration("1m").unwrap(), Duration::from_secs(60));
        assert_eq!(parse_size("64MB").unwrap(), 64 << 20);
        assert!(parse_size("1XB").is_err());
    }
}
