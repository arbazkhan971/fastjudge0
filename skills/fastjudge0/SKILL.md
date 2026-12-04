---
name: fastjudge0
description: Execute untrusted Python, Java, C++, C, SQL, JavaScript, or Bash code and unit-test batches inside isolated Linux isolate sandboxes via the Judge0-compatible FastJudge0 engine. Use when an agent needs fast code verification, RLVR/GRPO reward scoring, Judge0 API drop-in acceleration, or MCP code execution without slow Docker/Rails bottlenecks.
---

# FastJudge0 Agent Skill

FastJudge0 is a drop-in Rust replacement for Judge0 `1.13.1` that keeps `judge0/judge0:1.13.1` compilers and Linux `isolate --cg` sandboxing while sustaining **19,700+ test cases/min** on a single 16-vCPU VM.

## When to Use This Skill
- Running or verifying untrusted code (`Python 71`, `Java 62`, `C++ 54`, `C 50`, `SQL 82`, `JS 63`, `Bash 46`) inside a cgroup sandbox.
- Batch-grading multi-case coding problems or RLVR reward rollouts at high throughput (`POST /submissions/batch`).
- Replacing or accelerating an existing Judge0 deployment (`UPSTREAM_JUDGE0_URL` proxies rare languages automatically).
- Wiring an MCP code-execution tool (`examples/mcp_server.py`).

## Language IDs (Native Fast Path)
| ID | Language | Compiler / Runtime |
|---:|---|---|
| `71` | Python | Python 3.8.1 (AST compile once + `os.fork()` per case) |
| `62` | Java | OpenJDK 13.0.1 (`URLClassLoader` + exit trap + auto `isolate` fallback) |
| `54` | C++ | GCC 9.2.0 (`g++` compile once + `/dev/shm` cache) |
| `50` | C | GCC 9.2.0 (`gcc` compile once + `/dev/shm` cache) |
| `82` | SQL | SQLite 3.27.2 (fresh `db.sqlite` per case) |
| `63` | JavaScript | Node.js 12.14.0 |
| `46` | Bash | GNU Bash 5.0.0 |

Other IDs (Go `60`, PHP `68`, Rust `73`, TypeScript `74`, Kotlin `78`, etc.) automatically proxy if `UPSTREAM_JUDGE0_URL` is set.

## Standard Usage Pattern
1. Ensure FastJudge0 is running (requires Linux cgroup v1 `systemd.unified_cgroup_hierarchy=0`):
   ```bash
   docker compose up -d --build
   curl -sf http://127.0.0.1:2358/healthz
   ```
2. For multiple test cases on the same code, send **one** `POST /submissions/batch?base64_encoded=true` request so FastJudge0 compiles once and batches inside one `isolate` container:
   - Status `3` = Accepted, `4` = Wrong Answer, `5` = Time Limit Exceeded, `6` = Compilation Error, `7` = SIGSEGV, `11` = NZEC.
3. Prefer strict per-case `isolate` mode? Set `BATCH_HARNESS_ENABLED=false` (still keeps `/dev/shm` compile cache and pre-warmed box pool).
4. Use `examples/mcp_server.py` (Python stdlib only) to expose `execute_code` and `execute_test_suite` to any MCP-compatible agent.
