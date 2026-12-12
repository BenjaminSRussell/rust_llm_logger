//! Sends one streaming request through a running proxy (replaces the old curl shell scripts).
//!
//!   cargo run --example send_request -- ollama            # Ollama on :11434 via the proxy on :3000
//!   cargo run --example send_request -- openai 8080       # OpenAI-compatible server on :8080
//!   cargo run --example send_request -- ollama 11434 3000 # explicit backend and proxy ports
//!
//! Needs the proxy (`cargo run`) and a backend (a real server, or `cargo run --bin mock_server`) running.

use std::io::{Read, Write};
use std::net::TcpStream;

fn main() -> std::io::Result<()> {
    let mut args = std::env::args().skip(1);
    let kind = args.next().unwrap_or_else(|| "ollama".into());
    let (default_port, path, body) = match kind.as_str() {
        "ollama" => (
            11434,
            "/api/generate",
            r#"{"model":"llama2","prompt":"Explain the concept of recursion in programming","stream":true}"#,
        ),
        "openai" => (
            8080,
            "/v1/chat/completions",
            r#"{"model":"gpt-3.5-turbo","stream":true,"messages":[{"role":"user","content":"Explain recursion"}]}"#,
        ),
        other => {
            eprintln!("unknown kind {other:?}: use `ollama` or `openai`");
            std::process::exit(2);
        }
    };
    let backend: u16 = args
        .next()
        .and_then(|a| a.parse().ok())
        .unwrap_or(default_port);
    let proxy: u16 = args.next().and_then(|a| a.parse().ok()).unwrap_or(3000);

    let mut stream = TcpStream::connect(("127.0.0.1", proxy))?;
    write!(
        stream,
        "POST /proxy/{backend}{path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut out = String::new();
    stream.read_to_string(&mut out)?;
    println!("{out}");
    println!(
        "---\nCheck http://127.0.0.1:{proxy}/ (dashboard) and /metrics for the recorded call."
    );
    Ok(())
}
