# Security Policy

## Reporting a Vulnerability

If you discover a sandbox escape, cgroup containment issue, authentication bypass, or privilege escalation vulnerability in **FastJudge0**, please report it privately before opening a public issue:

- Open a private security advisory via GitHub Security Advisories: `https://github.com/arbazkhan971/fastjudge0/security/advisories/new`

Please include a minimal reproduction payload (`language_id`, `source_code`, `BATCH_HARNESS_ENABLED` setting, and kernel/cgroup configuration).

## Isolation & Trust Model

FastJudge0 enforces defense-in-depth inside Linux `isolate --cg` containers (built from `judge0/judge0:1.13.1`):

1. **OS Kernel Sandbox (`isolate --cg`):** Every untrusted execution runs inside unprivileged `isolate-box-<id>` UIDs with cgroup v1 CPU time (`-t`), wall time (`-w`), memory (`--cg-mem`), stack (`-k`), file size (`-f`), and process count (`-p`) limits, plus network disabled.
2. **Cross-Submission Boundary:** Different programs never share an `isolate` box or `/dev/shm` process state. Boxes are cleaned between leases and memory limits are reset before reuse.
3. **Same-Program Multi-Case Batching (`BATCH_HARNESS_ENABLED=true`):** Test cases belonging to the *same submission* share one `isolate --cg` box for 17×–75× speedup (fresh `URLClassLoader(..., PlatformClassLoader)` + `System.exit` trap + locale/timezone/thread-leak fallback for Java; `os.fork()` per case for Python). If any test case times out, OOMs, overflows the stack, or leaks threads, FastJudge0 automatically falls back to per-case `isolate` execution.
4. **Strict Per-Case Mode:** Set `BATCH_HARNESS_ENABLED=false` to force an independent `isolate --cg --run` invocation for every single test case while preserving `/dev/shm` compile caching and pre-warmed box pooling.
5. **Compile Timeout Handling:** Compilation timeouts (`status: TO`) are never cached in `/dev/shm` as permanent compilation errors.
