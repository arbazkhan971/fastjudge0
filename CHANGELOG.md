# Changelog

All notable changes to FastJudge0 are documented in this file following [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.3.1] - 2026-12-04

### Fixed
- Extract `mcp-publisher` from upstream `.tar.gz` release archive in `.github/workflows/release.yml` so tagged releases automatically publish `io.github.arbazkhan971/fastjudge0` to `registry.modelcontextprotocol.io`.

## [0.3.0] - 2026-12-04

### Added
- Pre-built multi-step release workflow pushing `ghcr.io/arbazkhan971/fastjudge0` OCI images with `io.modelcontextprotocol.server.name` labels and automated `mcp-publisher` registration to `registry.modelcontextprotocol.io`.
- `glama.json` ownership manifest and valid OCI `2025-12-11` `server.json`.
- Project governance & community files: `SECURITY.md`, `CHANGELOG.md`, `CODE_OF_CONDUCT.md`, `rustfmt.toml`, issue templates, and PR template.
- Strict `cargo fmt --check` CI enforcement.

## [0.2.0] - 2026-12-04

### Added
- Built-in Streamable HTTP MCP endpoint (`POST /mcp`) natively inside the Rust server exposing `execute_code` and `execute_test_suite`.
- Unauthenticated machine-discovery endpoints: `GET /.well-known/agent-card.json` (A2A), `GET /.well-known/ai-plugin.json`, `GET /llms.txt`, `GET /llms-full.txt`, and `GET /openapi.yaml`.
- Registry and agent tooling: `server.json`, `smithery.yaml`, `skills/fastjudge0/SKILL.md`, `AGENTS.md`, `examples/mcp_server.py`, and `examples/rlvr_batch_eval.py`.

## [0.1.0] - 2026-12-04

### Added
- Initial Rust (`tokio` + `axum`) drop-in Judge0 1.13.1 execution engine over Linux `isolate --cg`.
- Compile-once `/dev/shm` artifact cache with `OnceCell` singleflight deduplication and non-caching compile timeout handling.
- In-sandbox multi-case harnesses for Java 13 (`URLClassLoader` isolation + `System.exit` trap + automatic per-case `isolate` fallback), Python 3.8 (`os.fork()` per case), C, C++, and SQLite, plus transparent `UPSTREAM_JUDGE0_URL` proxy fallback.
- Verified 24/24 Judge0 parity suite and 19,729 subs/min `c6a.4xlarge` benchmark suite.
