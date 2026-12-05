#!/usr/bin/env python3
"""Zero-dependency MCP (Model Context Protocol) stdio server for FastJudge0.

Exposes two tools to AI coding agents (Claude Code, Cursor, Codex, etc.):
  - execute_code(language_id, source_code, stdin?, expected_output?, cpu_time_limit?, wall_time_limit?)
  - execute_test_suite(language_id, source_code, cases)

Environment variables:
  FASTJUDGE0_URL   Base URL (default: http://127.0.0.1:2358)
  FASTJUDGE0_TOKEN Optional X-Auth-Token header
"""
import base64
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

PROTOCOL_VERSION = "2025-03-26"
SERVER_INFO = {"name": "fastjudge0-mcp", "version": "0.6.0"}


def base_url() -> str:
    return os.environ.get("FASTJUDGE0_URL", "http://127.0.0.1:2358").rstrip("/")


def auth_token() -> str:
    return os.environ.get("FASTJUDGE0_TOKEN", "").strip()


def b64e(s: str) -> str:
    return base64.b64encode(s.encode("utf-8")).decode("ascii")


def b64d(s):
    if not s:
        return ""
    return base64.b64decode(s).decode("utf-8", errors="replace")


def api_request(method: str, path: str, payload=None):
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(f"{base_url()}{path}", data=data, method=method)
    req.add_header("Content-Type", "application/json")
    tok = auth_token()
    if tok:
        req.add_header("X-Auth-Token", tok)
    with urllib.request.urlopen(req, timeout=60) as resp:
        raw = resp.read().decode("utf-8")
        return json.loads(raw) if raw else {}


def run_batch(submissions):
    res = api_request("POST", "/submissions/batch?base64_encoded=true", {"submissions": submissions})
    ready = lambda r: isinstance(r.get("status"), dict) and (r["status"].get("id") or 0) >= 3
    if not all(ready(r) for r in res):
        tokens = [r["token"] for r in res]
        by_tok = {r["token"]: r for r in res}
        for _ in range(40):
            pending = [t for t in tokens if not ready(by_tok[t])]
            if not pending:
                break
            q = urllib.parse.quote(",".join(pending))
            poll = api_request("GET", f"/submissions/batch?tokens={q}&base64_encoded=true")
            for row in poll.get("submissions", []):
                if row and row.get("token"):
                    by_tok[row["token"]] = row
            time.sleep(0.1)
        res = [by_tok[t] for t in tokens]

    decoded = []
    for r in res:
        decoded.append({
            "token": r.get("token"),
            "status": r.get("status"),
            "stdout": b64d(r.get("stdout")),
            "stderr": b64d(r.get("stderr")),
            "compile_output": b64d(r.get("compile_output")),
            "time": r.get("time"),
            "wall_time": r.get("wall_time"),
            "memory_kb": r.get("memory"),
            "exit_code": r.get("exit_code"),
        })
    return decoded


TOOLS = [
    {
        "name": "execute_code",
        "description": (
            "Execute code inside a FastJudge0 Linux isolate sandbox. Native fast "
            "language_id values: 46=Bash, 50=C, 54=C++, 60=Go, 62=Java, 63=NodeJS, "
            "68=PHP, 71=Python3, 73=Rust, 74=TypeScript, 82=SQLite, 89=Multi-file "
            "(compile+run), plus any Judge0 language if upstream proxy enabled."
        ),
        "inputSchema": {
            "type": "object",
            "required": ["language_id"],
            "properties": {
                "language_id": {"type": "integer", "description": "Judge0 language ID (e.g. 71=Python, 62=Java, 54=C++, 89=Multi-file)"},
                "source_code": {"type": "string", "default": ""},
                "files": {
                    "type": "array",
                    "description": "Optional multi-file [{path, content}] entries written into sandbox root",
                    "items": {
                        "type": "object",
                        "required": ["path", "content"],
                        "properties": {
                            "path": {"type": "string"},
                            "content": {"type": "string"},
                        },
                    },
                },
                "stdin": {"type": "string", "default": ""},
                "expected_output": {"type": "string"},
                "cpu_time_limit": {"type": "number", "default": 5.0},
                "wall_time_limit": {"type": "number", "default": 10.0},
            },
        },
    },
    {
        "name": "execute_test_suite",
        "description": (
            "Compile once and execute multiple stdin/expected_output test cases against "
            "the same program in a single FastJudge0 batch (returns per-case status & summary)."
        ),
        "inputSchema": {
            "type": "object",
            "required": ["language_id", "cases"],
            "properties": {
                "language_id": {"type": "integer"},
                "source_code": {"type": "string", "default": ""},
                "files": {
                    "type": "array",
                    "description": "Optional multi-file [{path, content}] entries",
                    "items": {
                        "type": "object",
                        "required": ["path", "content"],
                        "properties": {
                            "path": {"type": "string"},
                            "content": {"type": "string"},
                        },
                    },
                },
                "cases": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "stdin": {"type": "string", "default": ""},
                            "expected_output": {"type": "string"},
                        },
                    },
                },
                "cpu_time_limit": {"type": "number", "default": 5.0},
                "wall_time_limit": {"type": "number", "default": 10.0},
            },
        },
    },
]


def handle_tool_call(name: str, args: dict):
    lang_id = int(args["language_id"])
    src_b64 = b64e(args.get("source_code", ""))
    files = args.get("files") or None
    cpu = float(args.get("cpu_time_limit", 5.0))
    wall = float(args.get("wall_time_limit", 10.0))

    if name == "execute_code":
        sub = {
            "language_id": lang_id,
            "source_code": src_b64,
            "stdin": b64e(args.get("stdin", "")),
            "cpu_time_limit": cpu,
            "wall_time_limit": wall,
        }
        if files:
            sub["files"] = files
        if "expected_output" in args and args["expected_output"] is not None:
            sub["expected_output"] = b64e(args["expected_output"])
        return run_batch([sub])[0]

    if name == "execute_test_suite":
        cases = args.get("cases", [])
        subs = []
        for c in cases:
            sub = {
                "language_id": lang_id,
                "source_code": src_b64,
                "stdin": b64e(c.get("stdin", "")),
                "cpu_time_limit": cpu,
                "wall_time_limit": wall,
            }
            if files:
                sub["files"] = files
            if c.get("expected_output") is not None:
                sub["expected_output"] = b64e(c["expected_output"])
            subs.append(sub)
        results = run_batch(subs)
        passed = sum(1 for r in results if (r.get("status") or {}).get("id") == 3)
        return {"passed": passed, "total": len(results), "results": results}

    raise ValueError(f"Unknown tool: {name}")


def send(obj: dict):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()


def main():
    for raw_line in sys.stdin:
        line = raw_line.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue

        method = msg.get("method")
        req_id = msg.get("id")
        if req_id is None:
            # JSON-RPC notification (e.g. notifications/initialized): no reply.
            continue

        try:
            if method == "initialize":
                result = {
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"tools": {}},
                    "serverInfo": SERVER_INFO,
                }
            elif method == "ping":
                result = {}
            elif method == "tools/list":
                result = {"tools": TOOLS}
            elif method == "tools/call":
                params = msg.get("params") or {}
                tool_res = handle_tool_call(params["name"], params.get("arguments") or {})
                result = {"content": [{"type": "text", "text": json.dumps(tool_res, indent=2)}]}
            else:
                send({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "error": {"code": -32601, "message": f"Method not found: {method}"},
                })
                continue
            send({"jsonrpc": "2.0", "id": req_id, "result": result})
        except Exception as exc:
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "isError": True,
                    "content": [{"type": "text", "text": f"Error: {exc}"}],
                },
            })


if __name__ == "__main__":
    main()
