# Rust Migration Notes

## Summary

This repository is already a Rust project. The proxy, parsers, persistence, metrics, dashboard, and CLI are all implemented in Rust (24 `.rs` files, about 3,000 lines including tests). The remaining non-Rust files are:

- `examples/ollama_request.sh` and `examples/openai_request.sh`: manual `curl` demos.
- `.github/workflows/ci.yml`: CI configuration (format, clippy, test).
- `README.md`, `.gitignore`, `Cargo.toml`, `Cargo.lock`: project metadata.

So the "conversion" question is already answered. This branch (`rust-conversion`) does not port new logic. It adds unit tests for two modules that had none, and it leaves all existing code unchanged.

## Current stack

- Runtime and HTTP: `tokio`, `axum` 0.7 (routing), `hyper` 1.x, `tower` 0.4, `tower-http`.
- Streaming parsers: a byte-level SSE framer (`src/parsers/sse.rs`), NDJSON for Ollama, SSE for OpenAI and Anthropic, and plain JSON for non-streaming responses.
- Persistence: `rusqlite` (bundled SQLite) with daily rollups and a `gc` subcommand.
- Metrics and UI: Prometheus text exposition (`src/prom.rs`) and an HTML dashboard (`src/dashboard.rs`).
- CLI: `clap` 4.4.18 (pinned).

## What converts to Rust, and what stays

| Component | Status | Why |
|---|---|---|
| Proxy, stream-tee, parsers, store, metrics | Already Rust | Hot path; no change needed |
| `examples/*.sh` | Non-Rust, optional | Manual demos only. Porting them would add a dependency (an HTTP client) for little value |
| CI workflow YAML | Stays | GitHub Actions configuration |
| Docs and config | Stays | Not code |

## Phase 1 (this branch)

- Unit tests for `src/parsers/sse.rs`: every delimiter form (`\n\n`, `\r\n\r\n`, `\r\r`), `data:` with and without a space, multi-line data joined by `\n`, comment and other-field lines ignored, incomplete events held until complete, CRLF split across chunks, a UTF-8 character split across chunks, and flushing an unterminated final event.
- Unit tests for `src/parsers/mod.rs`: content-type and request-path backend detection, including `/v1/messages` routing to Anthropic and passthrough for unknown types.
- Test count: 35 before, 47 after. All pass. `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` pass, matching CI.

## Later phases

- Phase 2: convert the two `curl` scripts in `examples/` to a Rust example or integration test that drives the proxy with a real HTTP client.
- Phase 3: fix the SSE framer's handling of mixed line endings (see Risks).
- Phase 4: the README's "Future Enhancements" list (PostgreSQL or ClickHouse persistence, auth, request filtering, rate limiting). Each would be a new module behind the existing store and telemetry interfaces.

## Build and test

```bash
cargo build
cargo test --all-targets
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
```

The first build downloads crates and compiles bundled SQLite, so it takes a few minutes.

## Risks

- Mixed line endings: the SSE framer recognizes `\n\n`, `\r\n\r\n`, and `\r\r` only. A stream that mixes endings, such as `\n\r\n`, is not split at that point, so two events can merge into one payload. Standard OpenAI and Anthropic streams use consistent endings, so this is unlikely in practice.
- Stale comment in `src/parsers/sse.rs`: the comment on `push` says the scan resumes where the last one stopped, but it rescans from the start of the buffer. The buffer is consumed per event, so this is correct but not as efficient as the comment suggests.
- `Cargo.lock` is tracked in git but also listed in `.gitignore`. Changes to it may be silently ignored by new contributors.
- `rusqlite` with the `bundled` feature adds compile time and a C toolchain requirement.
- The proxy forwards request bodies and headers upstream unchanged, so secrets in prompts are only masked in stored rows, not in traffic.
