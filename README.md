# FastJudge0

[![CI](https://github.com/arbazkhan971/fastjudge0/actions/workflows/ci.yml/badge.svg)](https://github.com/arbazkhan971/fastjudge0/actions/workflows/ci.yml)
[![Container](https://img.shields.io/badge/GHCR-arbazkhan971%2Ffastjudge0-2563eb.svg)](https://github.com/arbazkhan971/fastjudge0/pkgs/container/fastjudge0)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

<p align="center">
  <a href="https://arbazkhan971.github.io/fastjudge0/">Docs Portal</a> ·
  <a href="#security--isolation-hardening">Security Model</a> ·
  <a href="#quickstart">Quickstart</a> ·
  <a href="#for-ai-agents-mcp-2025-03-26-openapi--llmstxt">AI Agents & MCP</a> ·
  <a href="#recorded-benchmarks-and-honest-methodology">Benchmarks & Methodology</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

**A high-throughput, hardened code execution engine in Rust compatible with core Judge0 submission APIs.**  
Replaces Rails, Postgres, and Resque queues with an async `tokio` + `axum` orchestrator running Linux `isolate`, **compile-once artifact caching in `/dev/shm`**, **strict per-case sandboxing by default**, **host-side FD stdio capture**, **multi-file ZIP/`files[]`/ID `89`**, **embedded SQLite WAL token persistence**, **SSRF-safe webhooks**, **real-time SSE streaming (`/submissions/stream`) + Playground UI (`/ui`)**, **two container toolchain profiles** (`judge0/judge0:1.13.1` legacy and multi-arch `amd64`/`arm64` `:modern` Ubuntu 24.04 + `ioi/isolate` 2.x), and a built-in **MCP (`2025-03-26`)** endpoint.

---

## Why FastJudge0 Exists (And What Changed in `v0.7.0` & `v0.6.0`)

Stock [Judge0](https://github.com/judge0/judge0) recompiles source code from scratch for every test case and pushes every run through Rails → Postgres → Resque → `isolate --init`. Under compiled-language exam bursts (such as 10-case Java submissions) or RLVR evaluation loops, orchestration and duplicate `javac`/`g++` compiles dominate CPU time.

**FastJudge0 eliminates those bottlenecks without giving up kernel sandboxing:**
- **Compile Once + Refcounted `/dev/shm` Cache:** Identical `(toolchain, language, source_code, compiler_options)` batches compile once with `OnceCell` singleflight deduplication and `Arc` reference-counted cleanup. Compilation timeouts (`TO`), signals (`SG`), and isolate internal errors (`XX`) are never cached.
- **Two Runtime Profiles:**
  - `ghcr.io/arbazkhan971/fastjudge0:latest` (`Dockerfile`) — **All 47 Judge0 `1.13.1` languages natively** (Python 3.8/2.7, Java 13, GCC 7.4/8.3/9.2, Clang 7, Go, Rust, Node, TS, PHP, C# Mono, F#, R, Octave, Kotlin, Scala, Swift, Ruby, Perl, Haskell, SQLite, Bash, Multi-file ID `89`, etc.) on cgroup v1 hosts — zero `UPSTREAM_JUDGE0_URL` required.
  - `ghcr.io/arbazkhan971/fastjudge0:modern` (`Dockerfile.modern`) — **Ubuntu 24.04 + `ioi/isolate` 2.x** with Python 3.12, OpenJDK 21, GCC 13, Go 1.22, Rust 1.75, Node 18, TypeScript, PHP 8.3, and SQLite 3.45.

---

## Security & Isolation Hardening

- `v0.6.0` adds **native multi-file projects** (`additional_files` ZIP, inline `files[]`, and Judge0 `language_id = 89`), **SQLite WAL token persistence (`TOKEN_DB_PATH`)**, **SSRF-hardened `callback_url` webhooks**, **SSE streaming (`POST /submissions/stream`)**, a built-in **`GET /ui` playground**, pre-warmed C++ `<bits/stdc++.h>` PCH, and **multi-arch `linux/amd64,linux/arm64` `:modern` images**.
- `v0.5.0+` is gated in CI by [live E2E + adversarial security tests](benchmarks/ci_e2e_security_test.py) booted against the actual container image (including `docker restart` persistence):

- **Strict Per-Case Isolation by Default (`BATCH_HARNESS_ENABLED=false`):** Every test case executes in its own `isolate` invocation (`unprivileged isolate-box-<id>` UID, CPU, wall, memory, stack, file size, process caps, and network disabled).
- **Host-Side FD Stdio Capture Outside `/box`:** Stdin/stdout/stderr files live in a `0700` host directory outside the sandbox and are passed via inherited FDs, read with `O_NOFOLLOW | O_NONBLOCK`, regular-file checks, and `MAX_OUTPUT_BYTES` caps. Attacker symlinks (`ln -s /proc/1/environ _stdout.txt`), FIFOs (`mkfifo _stdout.txt`), and `/dev/zero` swaps cannot leak secrets, hang workers, or OOM the host.
- **Zero Cross-Tenant `/tmp` Reuse:** The `2 × WORKERS` box pool runs asynchronous `isolate --cleanup && --init` on every returned box off the hot path (clearing both `/box` and sandbox `/tmp`), permanently quarantining any box that fails cleanup/reinit or emits `status:XX`.
- **Flag & Auth Hardening:** Rejects dangerous compiler flags (`-wrapper`, `-fplugin`, `@file`, `-specs`, `..`, `-o`), enforces `AUTHZ_TOKEN` on `DELETE /submissions/:token`, compares tokens in constant time, rejects malformed proxy tokens (`%2F`), validates `Origin` on `/mcp`, and requires explicit identical limits if opt-in `BATCH_HARNESS_ENABLED=true` is enabled for trusted single-program batches.

See [SECURITY.md](SECURITY.md) for the complete trust model and opt-in harness caveats.

---

## Native Languages (12 Fast Routes) + Upstream Proxy

| `language_id` | Language | Legacy Base (`:latest`) | Modern Base (`:modern`) |
|---:|---|---|---|
| `46` | Bash | 5.0 | Ubuntu 24.04 Bash |
| `50` | C (GCC) | GCC 9.2.0 | GCC 13 |
| `54` | C++ (G++) | G++ 9.2.0 | G++ 13 |
| `60` | Go | Go 1.13.5 | Go 1.22 |
| `62` | Java | OpenJDK 13.0.1 | OpenJDK 21 |
| `63` | JavaScript | Node 12.14 | Node 18 |
| `68` | PHP | PHP 7.4.1 | PHP 8.3 |
| `71` | Python | Python 3.8.1 | Python 3.12 |
| `73` | Rust | rustc 1.40.0 | Ubuntu 24.04 rustc |
| `74` | TypeScript | tsc 3.7.4 | Ubuntu 24.04 tsc |
| `82` | SQL | SQLite 3.27.2 | SQLite 3.45 |
| `89` | Multi-file (`compile` + `run`) | Multi-file ZIP / `files[]` | Multi-file ZIP / `files[]` |

*Any other Judge0 `language_id` (Kotlin, Ruby, C#, Swift, etc.) proxies transparently when `UPSTREAM_JUDGE0_URL` is configured.*

---

## Quickstart

### Legacy Judge0 `1.13.1` Profile (cgroup v1 Linux host)

```bash
docker run -d --name fastjudge0 \
  --privileged --shm-size=2g --restart always \
  -p 2358:2358 \
  -e WORKERS=16 \
  -e AUTHN_TOKEN=change-me \
  -e AUTHZ_TOKEN=admin-secret \
  ghcr.io/arbazkhan971/fastjudge0:latest
```

### Modern Ubuntu 24.04 Profile (`ioi/isolate` 2.x, works on modern Linux/CI runners)

```bash
docker run -d --name fastjudge0 \
  --privileged --shm-size=2g --restart always \
  -p 2358:2358 \
  -e WORKERS=16 \
  -e AUTHN_TOKEN=change-me \
  -e AUTHZ_TOKEN=admin-secret \
  ghcr.io/arbazkhan971/fastjudge0:modern
```

### Kubernetes (Helm v3 OCI Chart)

```bash
helm install fastjudge0 oci://ghcr.io/arbazkhan971/charts/fastjudge0 --version 0.6.0
```

Production Docker Compose templates (including SQLite WAL volume persistence & Prometheus scraping) live in [deploy/](deploy/):
- [deploy/docker-compose.modern.yml](deploy/docker-compose.modern.yml) (`ghcr.io/arbazkhan971/fastjudge0:0.6.0-modern` + persistent volume)
- [deploy/docker-compose.hybrid.yml](deploy/docker-compose.hybrid.yml) (`fastjudge0` + Prometheus scraping `/metrics/prometheus`)

Verify health & run Python:

```bash
curl -s http://127.0.0.1:2358/healthz
# {"engine":"fastjudge0-rust","status":"ok"}

curl -s -X POST "http://127.0.0.1:2358/submissions/?base64_encoded=false" \
  -H "Content-Type: application/json" \
  -H "X-Auth-Token: change-me" \
  -d '{"language_id":71,"source_code":"print(6*7)","stdin":""}'
```

*(Supports both inline `wait=true` default and async `wait=false` submission receipts, `POST /submissions/stream` SSE, `GET /ui` playground, `additional_files` ZIP / inline `files[]`, SSRF-safe `callback_url`, `POST /submissions/batch` with optional `stop_on_first_failure: true`, `GET /metrics`, and `GET /metrics/prometheus` / OpenMetrics `# EOF` via `Accept: application/openmetrics-text`.)*

---

## For AI Agents (`MCP 2025-03-26`, OpenAPI & `llms.txt`)

- **Portal & Live Agent Docs:** [https://arbazkhan971.github.io/fastjudge0/](https://arbazkhan971.github.io/fastjudge0/)
- **Streamable HTTP MCP (`2025-03-26`):** `POST /mcp` (`execute_code`, `execute_test_suite`, localhost `Origin` guard)
- **Zero-Dep SDKs:**
  - Python ([sdks/python/fastjudge0.py](sdks/python/fastjudge0.py)): `pip install "https://github.com/arbazkhan971/fastjudge0/releases/download/v0.6.0/fastjudge0-0.6.0-py3-none-any.whl"` (multi-file `files[]`/`additional_files`, SSE `stream()`, `get_submission`, `delete_submission`, `grade_test_cases`)
  - Node 18+ ESM & TypeScript ([sdks/typescript/fastjudge0.mjs](sdks/typescript/fastjudge0.mjs), [fastjudge0.d.ts](sdks/typescript/fastjudge0.d.ts)): `npm install @arbazkhan971/fastjudge0 --registry=https://npm.pkg.github.com` or GitHub Release `.tgz`
  - Official Helm v3 Chart ([charts/fastjudge0/](charts/fastjudge0/)): `helm install fastjudge0 oci://ghcr.io/arbazkhan971/charts/fastjudge0 --version 0.6.0`
  - OpenAI & Anthropic tool schemas: [examples/agent_tool_schemas.json](examples/agent_tool_schemas.json)
- **Discovery Manifests:** [llms.txt](llms.txt), [llms-full.txt](llms-full.txt), [openapi.yaml](openapi.yaml), [.well-known/agent-card.json](.well-known/agent-card.json), [.well-known/ai-plugin.json](.well-known/ai-plugin.json), [server.json](server.json), and [skills/fastjudge0/SKILL.md](skills/fastjudge0/SKILL.md).

---

## Recorded Benchmarks and Honest Methodology

Every release compiles `fastjudge0` and boots the container in GitHub Actions to run [benchmarks/ci_e2e_security_test.py](benchmarks/ci_e2e_security_test.py) (verifying all 12 native languages, multi-file ZIP/inline/ID 89, SSE `/submissions/stream`, `/ui`, `docker restart` SQLite token persistence, SSRF blocks, Zip-Slip rejection, and 7 adversarial exploit probes).

Historically, [benchmarks/results_c6a_4xlarge.json](benchmarks/results_c6a_4xlarge.json) recorded `v0.1.0` burst throughput on a `c6a.4xlarge` (`WORKERS=16`) with the **opt-in** in-sandbox batch harness enabled:
- **Important caveats on that `v0.1.0` run:** FastJudge0 executed 1,000–2,000-case bursts (inline `wait=true`, Python sorting <= 149 integers, 40% warm template mix in the second Java run), whereas stock `judge0/judge0:1.13.1` executed 300-case bursts polled via backoff. On heavy CPU-bound batches (`1s+` per case) run serially inside the optional harness under light concurrency, stock Judge0's parallel worker fan-out can be faster per batch; FastJudge0's default `v0.5.0` **strict per-case mode** fans out across workers while preserving compile-once deduplication and pre-warmed box reuse.

---

## Configuration

| Variable | Default | Description |
|---|---|---|
| `BIND_ADDR` / `PORT` | `0.0.0.0` / `2358` | Listen address and port |
| `WORKERS` | *host CPU count* | Active concurrency & half of `2 × WORKERS` isolate box slots |
| `ISOLATE_CGROUP_MODE` | `auto` | `auto` (use `--cg` if supported, else `-m`), `cg` (require `--cg`), or `none` |
| `BATCH_HARNESS_ENABLED` | `false` | Strict per-case `isolate` by default; set `true` only for trusted single-program batches |
| `CACHE_DIR` / `CACHE_MAX_ENTRIES` / `CACHE_MAX_BYTES` | `/dev/shm/fastjudge0-cache` / `2048` / `1 GiB` | Bounded compile-once cache |
| `MAX_BATCH_SIZE` / `MAX_QUEUE_SIZE` | `100` / `2000` | Max cases per batch & concurrent request admission permits |
| `MAX_OUTPUT_BYTES` / `MAX_STORED_TOKENS` | `4 MiB` / `10000` | Stdout/stderr capture cap & in-memory token store cap |
| `TOKEN_DB_PATH` | `/tmp/fastjudge0-tokens.db` (Docker) | Optional SQLite WAL DB path for durable tokens across restarts |
| `ENABLE_CALLBACKS` / `ALLOW_PRIVATE_CALLBACKS` | `true` / `false` | Webhook delivery & SSRF protection toggle (DNS-pinned, no redirects) |
| `AUTHN_TOKEN` / `AUTHZ_TOKEN` | *(unset)* | Optional `X-Auth-Token` authn and `X-Auth-User` `DELETE` authz secrets |
| `UPSTREAM_JUDGE0_URL` | *(unset)* | Optional upstream Judge0 URL for non-native languages |

---

## License

[MIT](LICENSE) © [Arbaz Khan](https://github.com/arbazkhan971)
