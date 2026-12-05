# Changelog

All notable changes to FastJudge0 are documented in this file following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.5.0] - 2026-12-05

### Security & Isolation (P0 Fixes)
- **Host-side FD stdio capture outside `/box`:** `src/isolate.rs` opens stdin/stdout/stderr inside a `0700` host directory outside `/box`, attaches inherited file descriptors instead of `-i`/`-o`/`-r`, and reads output via `O_NOFOLLOW | O_NONBLOCK` + regular-file check + strict `MAX_OUTPUT_BYTES` cap on `spawn_blocking`. Blocks symlink host file reads, FIFO Tokio-worker hangs, and `/dev/zero` OOM attacks.
- **Strict per-case `isolate` by default:** `BATCH_HARNESS_ENABLED` now defaults to `false`. Multi-case batch harness execution is opt-in only for trusted/self-evaluated workloads and strictly requires identical limits and empty CLI arguments across cases (removing the previous `5s`/`10s` floors and `256 KB` Java output truncation).
- **Eliminated cross-tenant `/tmp` persistence:** `BoxPool` maintains `2 × WORKERS` box slots bounded by a `Semaphore`, runs full asynchronous `isolate --cleanup && --init` on every returned box off the hot path (wiping both `/box` and sandbox `/tmp`), and permanently quarantines boxes that fail cleanup/reinit or return `status:XX`.
- **Hardened compile cache & compiler flags:** Validates `compiler_options` against injection flags (`-wrapper`, `-fplugin`, `@file`, `-specs`, `..`, `-o`), never caches `TO`, `SG`, or `XX` compile failures, adds refcounted `ArtifactDir` RAII cleanup with byte budget (`CACHE_MAX_BYTES`), includes toolchain fingerprint in keys, and copies artifacts with `O_NOFOLLOW`.

### Added
- **Modern `ioi/isolate` 2.x + Ubuntu 24.04 Profile (`Dockerfile.modern`):** Ships `ghcr.io/arbazkhan971/fastjudge0:0.5.0-modern` (`:modern`) alongside the legacy `judge0/judge0:1.13.1` image, with automatic cgroup mode detection (`ISOLATE_CGROUP_MODE=auto|cg|none`).
- **Live CI E2E & Adversarial Security Gate (`benchmarks/ci_e2e_security_test.py`):** Boots the built `:modern` image on every push/PR/release and verifies all 11 languages, symlink/FIFO/`/dev/zero` probes, cross-tenant `/tmp` isolation, `0.5s` CPU TLE precision, `>256 KB` stdout, async `wait=false`, `AUTHZ_TOKEN` `DELETE` gating, MCP `2025-03-26`, and Python SDK grading.
- **Judge0 Parity & Observability Upgrades:** True async `wait=false` submissions, `stop_on_first_failure` batch option, lossless base64 byte round-trips, `exit_signal` field, `MAX_BATCH_SIZE` (`100`) & `DefaultBodyLimit` (`16 MiB`), constant-time `AUTHN`/`AUTHZ` token checks, token format validation blocking proxy `%2F` path traversal, valid OpenMetrics `# EOF` + monotonic latency `_sum`/`_count`, and compiled ESM/`.d.ts` Node 18+ output (`sdks/typescript/fastjudge0.mjs`).

## [0.4.0] - 2026-12-04

### Added
- Native fast paths expanding coverage from 7 to **11 Judge0 languages**: Go `60`, PHP `68`, Rust `73`, TypeScript `74`.
- Prometheus `/metrics/prometheus` exposition, Python/TS SDKs, agent tool schemas, and GitHub Pages portal.

## [0.3.1] - 2026-12-04

### Fixed
- Extract `mcp-publisher` from upstream `.tar.gz` release archive in `release.yml`.

## [0.3.0] - 2026-12-04

### Added
- Initial GHCR + Official MCP Registry automation and community health files.

## [0.2.0] - 2026-12-04

### Added
- Native Streamable HTTP `/mcp` endpoint, `.well-known/agent-card.json`, `llms.txt`, and `openapi.yaml`.

## [0.1.0] - 2026-12-04

### Added
- Initial Rust (`tokio` + `axum`) Judge0 engine over Linux `isolate --cg`.
