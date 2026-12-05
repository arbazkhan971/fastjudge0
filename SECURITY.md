# Security Policy

## Reporting a Vulnerability

If you discover a sandbox escape, cgroup containment issue, authentication bypass, or privilege escalation vulnerability in **FastJudge0**, please report it privately before opening a public issue:

- Open a private security advisory via GitHub Security Advisories: `https://github.com/arbazkhan971/fastjudge0/security/advisories/new`

Please include a minimal reproduction payload (`language_id`, `source_code`, `BATCH_HARNESS_ENABLED` setting, and kernel/cgroup configuration).

## Isolation & Trust Model

FastJudge0 enforces strict defense-in-depth inside Linux `isolate` containers (available in both legacy `judge0/judge0:1.13.1` cgroup v1 and `:modern` Ubuntu 24.04 + `ioi/isolate` 2.x profiles):

1. **Strict Per-Case Isolation by Default (`BATCH_HARNESS_ENABLED=false`):** Every test case executes inside its own dedicated `isolate` invocation (`unprivileged isolate-box-<id>` UID, CPU `-t`, wall `-w`, memory `--cg-mem` / `-m`, stack `-k`, file size `-f`, process count `-p`, and network disabled).
2. **Host-Side FD Stdio Capture Outside `/box`:** FastJudge0 opens stdin/stdout/stderr inside a `0700` host directory outside the sandbox `/box` and attaches them via inherited file descriptors, reading output with `O_NOFOLLOW | O_NONBLOCK`, regular-file checks, and strict byte caps (`MAX_OUTPUT_BYTES`). Attacker symlinks, FIFOs, or `/dev/zero` swaps inside `/box` cannot leak host secrets, hang Tokio workers, or OOM the server.
3. **Zero Cross-Tenant `/tmp` Reuse:** The `2 × WORKERS` box pool runs full asynchronous `isolate --cleanup && --init` on every returned box off the hot path (clearing both `/box` and sandbox `/tmp`), and permanently quarantines any box that fails cleanup/reinit or emits `status:XX`.
4. **Hardened Compile Cache & Flag Validation:** Compiler flags are validated against injection flags (`-wrapper`, `-fplugin`, `@file`, `-specs`, path traversal). Only deterministic syntax/compile failures (`RE` / non-zero exit) are cached — compilation timeouts (`TO`), signals (`SG`), and isolate internal errors (`XX`) are never cached. Artifact directories are reference-counted (`Arc`) and copied via `O_NOFOLLOW` regular-file verification.
5. **Optional Trusted Multi-Case Harness (`BATCH_HARNESS_ENABLED=true`):** Intended **only** for self-evaluated / trusted RLVR workloads where maximizing single-program batch burst throughput outweighs strict per-case sandboxing. Because an in-sandbox harness shares UID and `/box` across test cases of the same submission, multi-tenant or adversarial exam deployments should keep the default `BATCH_HARNESS_ENABLED=false`.
6. **Auth & Destruction Guards:** Constant-time comparison on `AUTHN_TOKEN` / `AUTHZ_TOKEN`, strict token syntax validation (`[A-Za-z0-9_-]`), `AUTHZ_TOKEN` enforcement on `DELETE /submissions/:token`, and `Origin` header checks on Streamable HTTP `/mcp`.
