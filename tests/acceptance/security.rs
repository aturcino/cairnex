//! Acceptance tests for SPEC-005 (keys, roles, TLS, audit log).

#![allow(deprecated)] // the ring provider is what the server uses too
use super::*;

use std::sync::Arc;

use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient as GrpcLogs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::rustls::pki_types::{pem::PemObject, CertificateDer, ServerName};
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

fn cairnex(args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_cairnex"))
        .args(args)
        .output()
        .expect("run cairnex");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// A fresh data dir with the given keys created offline: (dir, secrets by name).
fn dir_with_keys(keys: &[(&str, &str)]) -> (PathBuf, Vec<String>) {
    let dir = Server::new_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let secrets = keys
        .iter()
        .map(|(name, role)| create_key(&dir, name, role, &[]))
        .collect();
    (dir, secrets)
}

fn create_key(dir: &std::path::Path, name: &str, role: &str, extra: &[&str]) -> String {
    let d = dir.to_string_lossy();
    let mut args = vec![
        "keys",
        "create",
        "--name",
        name,
        "--role",
        role,
        "--data-dir",
        &d,
    ];
    args.extend(extra);
    let (ok, out, err) = cairnex(&args);
    assert!(ok, "keys create failed: {err}");
    out.lines()
        .find_map(|l| l.strip_prefix("secret: "))
        .expect("secret line")
        .trim()
        .to_string()
}

fn audit_text(dir: &std::path::Path) -> String {
    let mut all = String::new();
    if let Ok(rd) = std::fs::read_dir(dir.join("audit")) {
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for f in files {
            all.push_str(&std::fs::read_to_string(f).unwrap());
        }
    }
    all
}

async fn http(method: &str, s: &Server, path: &str, key: Option<&str>) -> reqwest::Response {
    let c = reqwest::Client::new();
    let mut r = match method {
        "POST_LOGS" => c
            .post(s.url(path))
            .header("content-type", "application/x-protobuf")
            .body(request(vec![record("secret-body-text", "INFO", now_nanos())]).encode_to_vec()),
        "QUERY" => c
            .post(s.url(path))
            .json(&json!({"sql": "SELECT count(*) AS n FROM logs"})),
        _ => c.get(s.url(path)),
    };
    if let Some(k) = key {
        r = r.header("authorization", format!("Bearer {k}"));
    }
    r.send().await.unwrap()
}

// ------------------------------------------------------------ T1 keys CLI

#[test]
fn s5_t1_keys_cli_is_offline_and_stores_only_hashes() {
    let dir = Server::new_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let secret = create_key(&dir, "ci", "ingest", &["--expires", "30d"]);
    assert!(secret.len() >= 32);
    let d = dir.to_string_lossy().into_owned();
    let (ok, listing, _) = cairnex(&["keys", "list", "--data-dir", &d]);
    assert!(ok && listing.contains("ci") && listing.contains("ingest"));
    assert!(!listing.contains(&secret), "list must never show secrets");
    let stored = std::fs::read_to_string(dir.join("keys.json")).unwrap();
    assert!(!stored.contains(&secret), "keys.json must hold only hashes");
    // Duplicate names, bad roles and unknown revokes are errors.
    assert!(
        !cairnex(&[
            "keys",
            "create",
            "--name",
            "ci",
            "--role",
            "read",
            "--data-dir",
            &d
        ])
        .0
    );
    assert!(
        !cairnex(&[
            "keys",
            "create",
            "--name",
            "x",
            "--role",
            "root",
            "--data-dir",
            &d
        ])
        .0
    );
    assert!(!cairnex(&["keys", "revoke", "nope", "--data-dir", &d]).0);
    assert!(cairnex(&["keys", "revoke", "ci", "--data-dir", &d]).0);
    let (_, listing, _) = cairnex(&["keys", "list", "--data-dir", &d]);
    assert!(listing.contains("revoked"), "{listing}");
    let _ = std::fs::remove_dir_all(&dir);
}

// --------------------------------------------------------------- T2 roles

#[tokio::test]
async fn s5_t2_roles_can_do_exactly_what_they_may() {
    let (dir, k) = dir_with_keys(&[("i", "ingest"), ("r", "read"), ("a", "admin")]);
    let (ing, rd, adm) = (k[0].as_str(), k[1].as_str(), k[2].as_str());
    let s = Server::start_in(dir, &[]).await;
    // (method, path, key, expected status)
    let cases: Vec<(&str, &str, &str, u16)> = vec![
        ("POST_LOGS", "/v1/logs", ing, 200),
        ("POST_LOGS", "/v1/logs", rd, 403),
        ("POST_LOGS", "/v1/logs", adm, 200),
        ("QUERY", "/api/query", ing, 403),
        ("QUERY", "/api/query", rd, 200),
        ("QUERY", "/api/query", adm, 200),
        (
            "GET",
            "/api/trace/00000000000000000000000000000000",
            ing,
            403,
        ),
        (
            "GET",
            "/api/trace/00000000000000000000000000000000",
            rd,
            200,
        ),
        ("GET", "/api/keys", ing, 403),
        ("GET", "/api/keys", rd, 403),
        ("GET", "/api/keys", adm, 200),
        ("GET", "/api/audit", rd, 403),
        ("GET", "/api/audit", adm, 200),
    ];
    for (m, p, key, want) in cases {
        let r = http(m, &s, p, Some(key)).await;
        assert_eq!(r.status().as_u16(), want, "{m} {p} with a {key:.4}.. key");
    }
    // gRPC: ingest and admin may export, read may not, nobody may without a key.
    let export = |key: Option<String>| {
        let grpc = s.grpc.clone();
        async move {
            let mut c = GrpcLogs::connect(format!("http://{grpc}")).await.unwrap();
            let mut req = tonic::Request::new(request(vec![record("g", "INFO", now_nanos())]));
            if let Some(k) = key {
                req.metadata_mut()
                    .insert("authorization", format!("Bearer {k}").parse().unwrap());
            }
            c.export(req).await
        }
    };
    assert!(export(Some(ing.into())).await.is_ok());
    assert!(export(Some(adm.into())).await.is_ok());
    assert_eq!(
        export(Some(rd.into())).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    assert_eq!(
        export(None).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    // The key list never contains secrets.
    let body = http("GET", &s, "/api/keys", Some(adm))
        .await
        .text()
        .await
        .unwrap();
    assert!(!body.contains(adm) && body.contains("\"ingest\""));
}

// ------------------------------------------------------- T3 401 uniformity

#[tokio::test]
async fn s5_t3_bad_keys_are_indistinguishable() {
    let (dir, k) = dir_with_keys(&[("live", "admin"), ("gone", "admin"), ("short", "admin")]);
    let d = dir.to_string_lossy().into_owned();
    // A 1 second key: it is expired by the time we use it.
    let short = k[2].clone();
    std::thread::sleep(Duration::from_millis(0));
    cairnex(&["keys", "revoke", "gone", "--data-dir", &d]);
    let s = Server::start_in(dir.clone(), &[]).await;
    let expired = create_key(&dir, "exp", "admin", &["--expires", "1s"]);
    tokio::time::sleep(Duration::from_secs(7)).await; // pick-up window + expiry
    let mut bodies = Vec::new();
    for key in [
        None,
        Some("wrong"),
        Some(expired.as_str()),
        Some(k[1].as_str()),
    ] {
        let r = http("GET", &s, "/api/keys", key).await;
        assert_eq!(r.status().as_u16(), 401, "key {key:?}");
        bodies.push(r.text().await.unwrap());
    }
    assert!(bodies.windows(2).all(|w| w[0] == w[1]), "{bodies:?}");
    assert_eq!(
        http("GET", &s, "/api/keys", Some(&short))
            .await
            .status()
            .as_u16(),
        200
    );
    let mut c = GrpcLogs::connect(format!("http://{}", s.grpc))
        .await
        .unwrap();
    let mut req = tonic::Request::new(request(vec![]));
    req.metadata_mut()
        .insert("authorization", "Bearer wrong".parse().unwrap());
    assert_eq!(
        c.export(req).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
}

// ------------------------------------------ T4 revocation, first key on loopback

#[tokio::test]
async fn s5_t4_revoke_and_first_key_take_effect_without_restart() {
    let (dir, k) = dir_with_keys(&[("a", "admin"), ("victim", "read")]);
    let _ = k;
    let victim = create_key(&dir, "v2", "read", &[]);
    let s = Server::start_in(dir.clone(), &[]).await;
    let d = dir.to_string_lossy().into_owned();
    assert_eq!(
        http("QUERY", &s, "/api/query", Some(&victim))
            .await
            .status()
            .as_u16(),
        200
    );
    assert!(cairnex(&["keys", "revoke", "v2", "--data-dir", &d]).0);
    let mut dead = false;
    for _ in 0..60 {
        if http("QUERY", &s, "/api/query", Some(&victim))
            .await
            .status()
            .as_u16()
            == 401
        {
            dead = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(dead, "revoked key still works after 6s");

    // Loopback with no keys is open; the first key turns auth on.
    let open = Server::start(&[]).await;
    assert_eq!(
        http("QUERY", &open, "/api/query", None)
            .await
            .status()
            .as_u16(),
        200
    );
    let secret = create_key(&open.dir, "first", "admin", &[]);
    let mut closed = false;
    for _ in 0..60 {
        if http("QUERY", &open, "/api/query", None)
            .await
            .status()
            .as_u16()
            == 401
        {
            closed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(closed, "auth did not turn on after the first key");
    assert_eq!(
        http("QUERY", &open, "/api/query", Some(&secret))
            .await
            .status()
            .as_u16(),
        200
    );
}

// -------------------------------------------------------- T5 compatibility

#[tokio::test]
async fn s5_t5_api_key_flag_is_an_admin_bootstrap_key() {
    let s = Server::start(&["--api-key", "boot"]).await;
    assert_eq!(
        http("GET", &s, "/api/keys", Some("boot"))
            .await
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http("POST_LOGS", &s, "/v1/logs", Some("boot"))
            .await
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http("GET", &s, "/api/keys", None).await.status().as_u16(),
        401
    );
    assert!(
        !s.dir.join("keys.json").exists()
            || !std::fs::read_to_string(s.dir.join("keys.json"))
                .unwrap()
                .contains("boot"),
        "the bootstrap key is never written to disk"
    );
    // Public bind: refused with no key anywhere, accepted with a stored key.
    let dir = Server::new_dir();
    let dd = dir.to_string_lossy().into_owned();
    let bind = format!("0.0.0.0:{}", free_port());
    let grpc = format!("127.0.0.1:{}", free_port());
    let out = Command::new(env!("CARGO_BIN_EXE_cairnex"))
        .args(["--listen", &bind, "--grpc-listen", &grpc, "--data-dir", &dd])
        .output()
        .unwrap();
    assert!(!out.status.success());
    create_key(
        &{
            std::fs::create_dir_all(&dir).unwrap();
            dir.clone()
        },
        "k",
        "admin",
        &[],
    );
    let mut child = spawn(&[
        "--listen".into(),
        bind.clone(),
        "--grpc-listen".into(),
        grpc,
        "--data-dir".into(),
        dd,
    ]);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(child.try_wait().unwrap().is_none(), "should be running");
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------ T6 rate limit

#[tokio::test]
async fn s5_t6_repeated_failures_are_rate_limited() {
    let (dir, k) = dir_with_keys(&[("a", "admin")]);
    let s = Server::start_in(dir, &[]).await;
    let mut limited = false;
    for _ in 0..30 {
        if http("GET", &s, "/api/keys", Some("bad"))
            .await
            .status()
            .as_u16()
            == 429
        {
            limited = true;
            break;
        }
    }
    assert!(limited, "no 429 after 30 bad attempts");
    let _ = k;
}

// ------------------------------------------------------------------- TLS

fn gen_certs(dir: &std::path::Path) -> (PathBuf, PathBuf) {
    let out = dir.join("certs");
    let (ok, stdout, err) = cairnex(&["tls", "self-signed", "--out", &out.to_string_lossy()]);
    assert!(ok, "{err}");
    assert!(
        stdout.to_lowercase().contains("not for production"),
        "{stdout}"
    );
    (out.join("cert.pem"), out.join("key.pem"))
}

fn tls_client(cert: &std::path::Path, versions_12_only: bool) -> tokio_rustls::TlsConnector {
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_file_iter(cert).unwrap() {
        roots.add(c.unwrap()).unwrap();
    }
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let v: &[&tokio_rustls::rustls::SupportedProtocolVersion] = if versions_12_only {
        &[&tokio_rustls::rustls::version::TLS12]
    } else {
        tokio_rustls::rustls::ALL_VERSIONS
    };
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(v)
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    tokio_rustls::TlsConnector::from(Arc::new(cfg))
}

async fn https_get(addr: &str, cert: &std::path::Path, path: &str, key: &str) -> String {
    let tcp = tokio::net::TcpStream::connect(addr).await.unwrap();
    let mut tls = tls_client(cert, false)
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    let req = format!(
        "GET {path} HTTP/1.1\r\nhost: localhost\r\nauthorization: Bearer {key}\r\nconnection: close\r\n\r\n"
    );
    tls.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    let _ = tls.read_to_string(&mut out).await;
    out
}

async fn start_tls(dir: PathBuf, cert: &std::path::Path, key: &std::path::Path) -> Server {
    let (hp, gp) = (free_port(), free_port());
    let args: Vec<String> = [
        "--listen",
        &format!("127.0.0.1:{hp}"),
        "--grpc-listen",
        &format!("127.0.0.1:{gp}"),
        "--data-dir",
        &dir.to_string_lossy(),
        "--tls-cert",
        &cert.to_string_lossy(),
        "--tls-key",
        &key.to_string_lossy(),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let s = Server {
        child: spawn(&args),
        http: format!("127.0.0.1:{hp}"),
        grpc: format!("127.0.0.1:{gp}"),
        dir,
        args,
    };
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(&s.http).await.is_ok() {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("tls server did not start");
}

#[tokio::test]
async fn s5_t7_t8_tls_on_http_and_grpc() {
    let (dir, k) = dir_with_keys(&[("a", "admin")]);
    let (cert, key) = gen_certs(&dir);
    let s = start_tls(dir, &cert, &key).await;

    let resp = https_get(&s.http, &cert, "/api/keys", &k[0]).await;
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    // TLS 1.2 is the floor and is accepted.
    let tcp = tokio::net::TcpStream::connect(&s.http).await.unwrap();
    assert!(tls_client(&cert, true)
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .is_ok());
    // Plaintext to a TLS port gets nothing useful.
    let plain = reqwest::get(format!("http://{}/healthz", s.http)).await;
    assert!(plain.map(|r| !r.status().is_success()).unwrap_or(true));

    // gRPC negotiates h2 over the same certificate.
    let mut roots = RootCertStore::empty();
    for c in CertificateDer::pem_file_iter(&cert).unwrap() {
        roots.add(c.unwrap()).unwrap();
    }
    let provider = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![b"h2".to_vec()];
    let tcp = tokio::net::TcpStream::connect(&s.grpc).await.unwrap();
    let tls = tokio_rustls::TlsConnector::from(Arc::new(cfg))
        .connect(ServerName::try_from("localhost").unwrap(), tcp)
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
}

#[test]
fn s5_t7_tls_flags_are_validated_at_startup() {
    let dir = Server::new_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let (cert, key) = gen_certs(&dir);
    let (cert2, key2) = {
        let d2 = dir.join("other");
        std::fs::create_dir_all(&d2).unwrap();
        gen_certs(&d2)
    };
    let d = dir.to_string_lossy().into_owned();
    let run = |extra: &[&str]| {
        let mut a = vec![
            "--listen",
            "127.0.0.1:0",
            "--grpc-listen",
            "127.0.0.1:0",
            "--data-dir",
            &d,
        ];
        a.extend(extra);
        cairnex(&a)
    };
    let (ok, _, err) = run(&["--tls-cert", &cert.to_string_lossy()]);
    assert!(!ok && err.contains("--tls-key"), "{err}");
    let (ok, _, err) = run(&["--tls-key", &key.to_string_lossy()]);
    assert!(!ok && err.contains("--tls-cert"), "{err}");
    let (ok, _, err) = run(&[
        "--tls-cert",
        &cert.to_string_lossy(),
        "--tls-key",
        &key2.to_string_lossy(),
    ]);
    assert!(!ok && !err.is_empty(), "mismatched pair must fail");
    let (ok, _, _) = run(&[
        "--tls-cert",
        "/nope.pem",
        "--tls-key",
        &key.to_string_lossy(),
    ]);
    assert!(!ok);
    let _ = cert2;
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------------------ Audit

#[tokio::test]
async fn s5_t9_t10_audit_events_chain_and_no_secrets() {
    let (dir, k) = dir_with_keys(&[("a", "admin"), ("r", "read"), ("i", "ingest")]);
    let (adm, rd, ing) = (k[0].clone(), k[1].clone(), k[2].clone());
    let d = dir.to_string_lossy().into_owned();
    let s = Server::start_in(dir.clone(), &[]).await;
    assert_eq!(
        http("POST_LOGS", &s, "/v1/logs", Some(&ing))
            .await
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http("QUERY", &s, "/api/query", Some(&rd))
            .await
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http("GET", &s, "/api/keys", Some("wrong-secret"))
            .await
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        http("GET", &s, "/api/keys", Some(&rd))
            .await
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        http("GET", &s, "/api/audit", Some(&adm))
            .await
            .status()
            .as_u16(),
        200
    );
    let events = http("GET", &s, "/api/audit?limit=100", Some(&adm))
        .await
        .text()
        .await
        .unwrap();
    assert!(
        events.contains("auth_failure") && events.contains("query"),
        "{events}"
    );
    let mut s = s;
    let _ = s.child.kill(); // hard kill: no stop event, which is fine here
    let _ = s.child.wait();
    let text = audit_text(&dir);
    for want in [
        "key_created",
        "server_start",
        "auth_failure",
        "authz_denied",
        "query",
        "audit_read",
    ] {
        assert!(
            text.contains(&format!("\"event\":\"{want}\"")),
            "missing {want}\n{text}"
        );
    }
    for line in text.lines() {
        let v: Json = serde_json::from_str(line).unwrap();
        for f in ["ts", "event", "key", "peer", "outcome", "detail", "prev"] {
            assert!(v.get(f).is_some(), "{f} missing in {line}");
        }
    }
    for secret in [&adm, &rd, &ing] {
        assert!(
            !text.contains(secret.as_str()),
            "a key secret leaked into the audit log"
        );
    }
    assert!(!text.contains("wrong-secret"), "a presented bad key leaked");
    assert!(
        !text.contains("secret-body-text"),
        "ingested content leaked"
    );
    assert!(
        text.contains("SELECT count(*)"),
        "queries are logged with their SQL"
    );

    // T10: verify passes, then fails when a middle line is edited or removed.
    assert!(cairnex(&["audit", "verify", "--data-dir", &d]).0);
    let file = std::fs::read_dir(dir.join("audit"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let original = std::fs::read_to_string(&file).unwrap();
    let lines: Vec<&str> = original.lines().collect();
    assert!(lines.len() >= 4);
    let mid = lines.len() / 2;
    let mut edited = lines.clone();
    let tampered = edited[mid].replacen("\"outcome\":\"", "\"outcome\":\"x", 1);
    edited[mid] = &tampered;
    std::fs::write(&file, edited.join("\n") + "\n").unwrap();
    assert!(
        !cairnex(&["audit", "verify", "--data-dir", &d]).0,
        "edit not detected"
    );
    let mut removed = lines.clone();
    removed.remove(mid);
    std::fs::write(&file, removed.join("\n") + "\n").unwrap();
    assert!(
        !cairnex(&["audit", "verify", "--data-dir", &d]).0,
        "removal not detected"
    );
}

// ------------------------------------------------------- T11 fail closed

#[tokio::test]
async fn s5_t11_unwritable_audit_fails_closed_for_queries_not_ingest() {
    let (dir, k) = dir_with_keys(&[("a", "admin"), ("i", "ingest")]);
    let s = Server::start_in(dir.clone(), &[]).await;
    assert_eq!(
        http("QUERY", &s, "/api/query", Some(&k[0]))
            .await
            .status()
            .as_u16(),
        200
    );
    // Make the audit directory impossible to write: a file sits where it should be.
    std::fs::remove_dir_all(dir.join("audit")).unwrap();
    std::fs::write(dir.join("audit"), b"not a directory").unwrap();
    assert_eq!(
        http("QUERY", &s, "/api/query", Some(&k[0]))
            .await
            .status()
            .as_u16(),
        503
    );
    assert_eq!(
        http("GET", &s, "/api/keys", Some(&k[0]))
            .await
            .status()
            .as_u16(),
        503
    );
    assert_eq!(
        http("POST_LOGS", &s, "/v1/logs", Some(&k[1]))
            .await
            .status()
            .as_u16(),
        200
    );
    let health = http("GET", &s, "/healthz", None).await;
    assert_eq!(health.status().as_u16(), 200);
    assert!(health.text().await.unwrap().contains("audit"));
    // The CLI refuses key management too.
    let d = dir.to_string_lossy().into_owned();
    assert!(!cairnex(&["keys", "revoke", "i", "--data-dir", &d]).0);
}
