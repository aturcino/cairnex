//! Acceptance tests for SPEC-004 sections 1 to 6 (`cairnex dev`, demo data,
//! the CAIRNEX_DEV key for Docker).

use super::*;

use std::io::{BufRead, Read};

struct Dev {
    child: Child,
    http: String,
    dir: PathBuf,
}

impl Dev {
    fn spawn(dir: &std::path::Path, hp: u16, gp: u16, args: &[&str]) -> Child {
        Command::new(env!("CARGO_BIN_EXE_cairnex"))
            .arg("dev")
            .args(["--listen", &format!("127.0.0.1:{hp}")])
            .args(["--grpc-listen", &format!("127.0.0.1:{gp}")])
            .args(["--data-dir", &dir.to_string_lossy()])
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn cairnex dev")
    }

    async fn start(args: &[&str]) -> Dev {
        let dir = std::env::temp_dir().join(format!(
            "cairnex-dev-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        Dev::start_in(dir, args).await
    }

    async fn start_in(dir: PathBuf, args: &[&str]) -> Dev {
        let (hp, gp) = (free_port(), free_port());
        let child = Dev::spawn(&dir, hp, gp, args);
        let dev = Dev {
            child,
            http: format!("127.0.0.1:{hp}"),
            dir,
        };
        for _ in 0..100 {
            if let Ok(r) = reqwest::get(format!("http://{}/healthz", dev.http)).await {
                if r.status().is_success() {
                    return dev;
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("cairnex dev did not become ready");
    }

    /// Stop the process and return everything it printed to stdout.
    fn stop(&mut self) -> String {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let mut out = String::new();
        if let Some(mut so) = self.child.stdout.take() {
            let _ = so.read_to_string(&mut out);
        }
        out
    }

    async fn count(&self, sql: &str) -> i64 {
        let r = reqwest::Client::new()
            .post(format!("http://{}/api/query", self.http))
            .json(&json!({ "sql": sql }))
            .send()
            .await
            .unwrap();
        let v: Json = r.json().await.unwrap();
        v["rows"][0]["n"]
            .as_i64()
            .unwrap_or_else(|| panic!("bad result: {v}"))
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test]
async fn s4_t1_dev_prints_urls_and_a_working_curl() {
    let mut dev = Dev::start(&[]).await;
    let out = dev.stop();
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines.len() <= 15, "{} lines:\n{out}", lines.len());

    // Order: UI URL, then OTLP endpoints, then the curl command.
    let ui = out
        .find(&format!("UI:         http://{}", dev.http))
        .expect("UI url");
    let otlp = out.find("OTLP/HTTP:").expect("otlp endpoint");
    let curl = out.find("curl ").expect("curl command");
    assert!(ui < otlp && otlp < curl, "wrong order:\n{out}");

    // The printed command, replayed: payload after -d, URL at the end.
    let line = lines
        .iter()
        .find(|l| l.trim_start().starts_with("curl "))
        .unwrap();
    let payload = line
        .split("-d '")
        .nth(1)
        .unwrap()
        .split("' http")
        .next()
        .unwrap();
    let url = line.split_whitespace().last().unwrap();
    assert_eq!(url, format!("http://{}/v1/logs", dev.http));

    // Restart (same data dir) so there is a server to send the printed log to.
    let dir = dev.dir.clone();
    let dev2 = Dev::start_in(dir, &[]).await;
    let r = reqwest::Client::new()
        .post(format!("http://{}/v1/logs", dev2.http))
        .header("content-type", "application/json")
        .body(payload.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    for _ in 0..100 {
        if dev2
            .count("SELECT count(*) AS n FROM logs WHERE body = 'hello from curl'")
            .await
            == 1
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the printed curl command did not store a log");
}

#[tokio::test]
async fn s4_t2_demo_data_is_queryable_correlated_labeled_and_seeded_once() {
    let mut dev = Dev::start(&["--demo"]).await;
    let logs = dev.count("SELECT count(*) AS n FROM logs").await;
    let spans = dev.count("SELECT count(*) AS n FROM spans").await;
    let metrics = dev.count("SELECT count(*) AS n FROM metrics").await;
    assert!(
        logs > 0 && spans > 0 && metrics > 0,
        "{logs}/{spans}/{metrics}"
    );

    let joined = dev
        .count("SELECT count(*) AS n FROM logs l JOIN spans s ON l.trace_id = s.trace_id")
        .await;
    assert!(joined > 0);

    for table in ["logs", "spans", "metrics"] {
        let unlabeled = dev
            .count(&format!(
                "SELECT count(*) AS n FROM {table} WHERE resource_attrs NOT LIKE '%\"cairnex.demo\":\"true\"%'"
            ))
            .await;
        assert_eq!(unlabeled, 0, "{table} has unlabeled rows");
    }
    assert!(dev.stop().contains("Demo data loaded"));

    // A restart with --demo on the same data does not duplicate the demo set.
    let dev2 = Dev::start_in(dev.dir.clone(), &["--demo"]).await;
    assert_eq!(dev2.count("SELECT count(*) AS n FROM logs").await, logs);
    assert_eq!(dev2.count("SELECT count(*) AS n FROM spans").await, spans);
}

#[tokio::test]
async fn s4_t3_dev_refuses_taken_ports_and_public_binds() {
    // A taken port: fail, naming the port and the flag.
    let blocker = TcpListener::bind("127.0.0.1:0").unwrap();
    let taken = blocker.local_addr().unwrap().port();
    let out = Command::new(env!("CARGO_BIN_EXE_cairnex"))
        .args(["dev", "--listen", &format!("127.0.0.1:{taken}")])
        .args(["--grpc-listen", &format!("127.0.0.1:{}", free_port())])
        .args([
            "--data-dir",
            &std::env::temp_dir()
                .join("cairnex-dev-taken")
                .to_string_lossy(),
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains(&format!("port {taken}")), "{err}");
    assert!(err.contains("--listen"), "{err}");

    // A public bind: fail, even with a key.
    for extra in [&[][..], &["--api-key", "k"][..]] {
        let out = Command::new(env!("CARGO_BIN_EXE_cairnex"))
            .args(["dev", "--listen", "0.0.0.0:4318"])
            .args(extra)
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("localhost"));
    }
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("cairnex-dev-taken"));
}

#[tokio::test]
async fn s4_t5_cairnex_dev_env_generates_a_key_for_public_binds() {
    let dir = std::env::temp_dir().join(format!("cairnex-env-test-{}", std::process::id()));
    let hp = free_port();
    let mut child = Command::new(env!("CARGO_BIN_EXE_cairnex"))
        .args(["--listen", &format!("0.0.0.0:{hp}")])
        .args(["--grpc-listen", &format!("127.0.0.1:{}", free_port())])
        .args(["--data-dir", &dir.to_string_lossy()])
        .env("CAIRNEX_DEV", "1")
        .env_remove("CAIRNEX_API_KEY")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let url = format!("http://127.0.0.1:{hp}/api/query");
    let mut ready = false;
    for _ in 0..100 {
        if reqwest::get(format!("http://127.0.0.1:{hp}/healthz"))
            .await
            .is_ok()
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready);
    // The first line printed is the generated key.
    let mut first = String::new();
    std::io::BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut first)
        .unwrap();
    let key = first
        .split("generated one: ")
        .nth(1)
        .expect("printed key")
        .trim();
    assert_eq!(key.len(), 48);
    let c = reqwest::Client::new();
    assert_eq!(
        c.post(&url).json(&json!({})).send().await.unwrap().status(),
        401
    );
    let ok = c
        .post(&url)
        .header("x-api-key", key)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
