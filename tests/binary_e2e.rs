//! End-to-end against the real `rust_llm_logger` binary (not the in-process router): a raw-TCP upstream
//! speaks Ollama NDJSON, the binary proxies it, persists to SQLite, exposes /metrics and the dashboard,
//! and `gc` rolls the rows up. Also covers the config-error exit code.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const NDJSON: &str = concat!(
    "{\"model\":\"acme-local\",\"response\":\"Hel\",\"done\":false}\n",
    "{\"model\":\"acme-local\",\"response\":\"lo\",\"done\":false}\n",
    "{\"model\":\"acme-local\",\"response\":\"\",\"done\":true,\"prompt_eval_count\":11,\"eval_count\":22}\n",
);

const SSE: &str = concat!(
    "data: {\"model\":\"gpt-test\",\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}

",
    "data: {\"model\":\"gpt-test\",\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":22}}

",
    "data: [DONE]

",
);

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Minimal upstream: every request gets the NDJSON stream back.
fn spawn_upstream() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                let mut seen = Vec::new();
                // read until the end of the headers plus the (small) JSON body
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    seen.extend_from_slice(&buf[..n]);
                    if seen.windows(4).any(|w| w == b"\r\n\r\n") && seen.ends_with(b"}") {
                        break;
                    }
                }
                let (ctype, payload) = if seen.starts_with(b"POST /v1/chat/completions") {
                    ("text/event-stream", SSE)
                } else {
                    ("application/x-ndjson", NDJSON)
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
            });
        }
    });
    port
}

fn http(port: u16, request: &str) -> String {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s.write_all(request.as_bytes()).unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    String::from_utf8_lossy(&out).into_owned()
}

fn get(port: u16, path: &str) -> String {
    http(
        port,
        &format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
    )
}

struct Proxy(Child);
impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_proxy(bind_port: u16, allowed: u16, db: &std::path::Path) -> Proxy {
    start_proxy_with_pricing(bind_port, allowed, db, "")
}

fn start_proxy_with_pricing(
    bind_port: u16,
    allowed: u16,
    db: &std::path::Path,
    pricing: &str,
) -> Proxy {
    let child = Command::new(env!("CARGO_BIN_EXE_rust_llm_logger"))
        .env("LLM_LOGGER_BIND", format!("127.0.0.1:{bind_port}"))
        .env("ALLOWED_BACKEND_PORTS", allowed.to_string())
        .env("METRICS_DB", db)
        .env("LLM_LOGGER_PRICING", pricing)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn proxy");
    let proxy = Proxy(child);
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if TcpStream::connect(("127.0.0.1", bind_port)).is_ok() {
            return proxy;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("proxy did not start listening");
}

#[test]
fn real_binary_proxies_persists_exposes_metrics_and_gcs() {
    let upstream = spawn_upstream();
    let port = free_port();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("calls.db");
    let proxy = start_proxy(port, upstream, &db);

    assert!(get(port, "/").contains("No calls recorded yet"));

    let body = r#"{"model":"acme-local","prompt":"my key is sk-proj-ABCDEFGHIJKLMNOPQRSTUV ok"}"#;
    let resp = http(
        port,
        &format!(
            "POST /proxy/{upstream}/api/generate HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nAuthorization: Bearer sk-live-SECRETSECRETSECRET\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
    assert!(resp.contains("\"done\":true"), "{resp}");

    // recording happens after the stream ends
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut metrics = String::new();
    while Instant::now() < deadline {
        metrics = get(port, "/metrics");
        if metrics.contains(r#"llm_requests_total{model="acme-local",outcome="ok"} 1"#) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        metrics.contains(r#"llm_requests_total{model="acme-local",outcome="ok"} 1"#),
        "{metrics}"
    );
    assert!(
        metrics.contains(r#"llm_completion_tokens_total{model="acme-local"} 22"#),
        "{metrics}"
    );

    let page = get(port, "/");
    assert!(
        page.contains("acme-local") && page.contains("<table>"),
        "{page}"
    );
    assert!(
        !page.contains("sk-proj") && !page.contains("SECRETSECRET"),
        "secrets must never reach the dashboard"
    );

    // disallowed backend port and invalid port are rejected before any upstream call
    let other = upstream.wrapping_add(1).max(1025);
    let r = http(
        port,
        &format!("GET /proxy/{other}/x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n"),
    );
    assert!(r.starts_with("HTTP/1.1 403"), "{r}");
    let r = http(
        port,
        "GET /proxy/notaport/x HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n",
    );
    assert!(r.starts_with("HTTP/1.1 400"), "{r}");

    drop(proxy); // release the SQLite file before gc

    let out = Command::new(env!("CARGO_BIN_EXE_rust_llm_logger"))
        .args(["gc", "--days", "0"])
        .env("METRICS_DB", &db)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout} {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("deleted 1 call(s)") && stdout.contains("1 rollup group(s)"),
        "{stdout}"
    );
}

#[test]
fn bad_configuration_exits_with_code_2() {
    let run = |envs: &[(&str, &str)], args: &[&str]| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_rust_llm_logger"));
        c.args(args)
            .env_remove("METRICS_DB")
            .env_remove("ALLOWED_BACKEND_PORTS");
        for (k, v) in envs {
            c.env(k, v);
        }
        c.output().unwrap()
    };
    let out = run(&[("ALLOWED_BACKEND_PORTS", "abc")], &[]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("invalid port"));
    let out = run(&[("ALLOWED_BACKEND_PORTS", "0")], &[]);
    assert_eq!(out.status.code(), Some(2));
    let out = run(&[], &["gc"]); // gc without a database
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("METRICS_DB"));
}

#[test]
fn real_binary_handles_openai_sse_usage_and_custom_pricing() {
    let upstream = spawn_upstream();
    let port = free_port();
    let dir = tempfile::tempdir().unwrap();
    let pricing = dir.path().join("prices.json");
    std::fs::write(
        &pricing,
        r#"{"gpt-test":{"prompt_per_1k":1.0,"completion_per_1k":2.0}}"#,
    )
    .unwrap();
    let _proxy = start_proxy_with_pricing(
        port,
        upstream,
        &dir.path().join("c.db"),
        pricing.to_str().unwrap(),
    );

    let body = r#"{"model":"gpt-test","stream":true,"messages":[{"role":"user","content":"hi"}]}"#;
    let resp = http(
        port,
        &format!(
            "POST /proxy/{upstream}/v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ),
    );
    assert!(
        resp.starts_with("HTTP/1.1 200") && resp.contains("[DONE]"),
        "{resp}"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut metrics = String::new();
    while Instant::now() < deadline {
        metrics = get(port, "/metrics");
        if metrics.contains(r#"llm_prompt_tokens_total{model="gpt-test"} 11"#) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        metrics.contains(r#"llm_prompt_tokens_total{model="gpt-test"} 11"#),
        "{metrics}"
    );
    assert!(
        metrics.contains(r#"llm_completion_tokens_total{model="gpt-test"} 22"#),
        "{metrics}"
    );
    assert!(
        metrics.contains(r#"llm_estimated_cost_usd_total{model="gpt-test"} 0.055"#),
        "custom price file must be applied: {metrics}"
    );
}
