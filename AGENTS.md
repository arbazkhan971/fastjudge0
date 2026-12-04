# FastJudge0 — Agent Contributor Guide

- **Stack:** Rust 2021 (`tokio`, `axum`, `reqwest`, `dashmap`, `serde`), Java 13 (`harness/BatchRunner.java`), Python 3 (`harness/batch_runner.py`, `harness/batch_exec.py`), Docker image `FROM judge0/judge0:1.13.1`.
- **Machine-readable index:** Read [`llms.txt`](llms.txt) and [`openapi.yaml`](openapi.yaml) for the complete HTTP contract.

## Commands
- Unit & HTTP wire tests (works on macOS or Linux, no `isolate` required):
  ```bash
  cargo test
  cargo clippy --all-targets -- -D warnings
  ```
- Stdio MCP server smoke check:
  ```bash
  FASTJUDGE0_URL=http://127.0.0.1:2358 python3 examples/mcp_server.py
  ```
- Parity test vs Stock Judge0 (requires Linux host with cgroup v1 + Docker):
  ```bash
  python3 benchmarks/parity_test.py --stock http://127.0.0.1:2358 --fast http://127.0.0.1:2359
  ```

## Architecture Map
- `src/api.rs` — Axum HTTP routes, `X-Auth-Token` / `?authn_token=` auth, `?fields=` filtering, upstream proxy fallback, queue backpressure (`503`).
- `src/runner.rs` — Program deduplication, `/dev/shm` `CompileCache` coordination, in-sandbox batch harness orchestration with automatic per-case `isolate` fallback.
- `src/isolate.rs` — Pre-warmed `BoxPool` (`box_id_start..`) and cgroup v1 `memory.memsw.limit_in_bytes` / `memory.limit_in_bytes` reset + `isolate --cg` execution.
- `src/cache.rs` — `OnceCell` singleflight compile cache + `DashMap` TTL `TokenStore`.
- `src/types.rs` — Judge0 1.13.1 request/response structs, flexible string/number/bool serde, stdout normalization (`normalize_output_for_compare`).
- `harness/` — In-sandbox multi-case runners (`BatchRunner.java`, `batch_runner.py`, `batch_exec.py`).

## Coding Rules
- Never cache compilation timeouts (`status: TO`) as permanent compile errors.
- Keep `fastjudge0` 100% Judge0 1.13.1 wire-compatible: every `language_id` accepts int or string; all routes accept with/without trailing slash where applicable.
- Keep all sandboxed file writes world-readable (`0644` files, `0755` bins, `0777` `_fj_out`) so `isolate` unprivileged UIDs work cleanly.
