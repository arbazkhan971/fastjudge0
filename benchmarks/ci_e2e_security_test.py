#!/usr/bin/env python3
"""Live end-to-end functional & adversarial security suite executed in CI
against a running FastJudge0 container.

Covers:
1. All 11 native languages (Bash, C, C++, Go, Java, JS, PHP, Python, Rust, TS, SQLite)
   including Accepted + Wrong Answer / Compile Error checks.
2. Adversarial security & isolation probes:
   - Symlink read attack (`ln -s /proc/1/environ _stdout.txt`)
   - FIFO hang DoS attack (`mkfifo _stdout.txt`)
   - Unbounded device OOM attack (`ln -s /dev/zero _stdout.txt`)
   - Cross-tenant `/tmp` persistence probe across submissions
   - Dangerous `compiler_options` (`-wrapper ...`) rejection
   - Strict CPU TLE precision (`cpu_time_limit=0.5`, proving no 5s floor)
   - Large >256 KB stdout accuracy + `DELETE` `AUTHZ_TOKEN` enforcement + MCP 2025-03-26 + SDK poll
"""
from __future__ import annotations

import argparse
import base64
import io
import json
import os
import sys
import time
import urllib.error
import urllib.request
import zipfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "sdks", "python"))
from fastjudge0 import FastJudge0Client, FastJudge0Error  # noqa: E402

BASE = os.environ.get("FASTJUDGE0_URL", "http://127.0.0.1:2358").rstrip("/")
TOKEN = os.environ.get("AUTHN_TOKEN", "ci-secret")
ADMIN = os.environ.get("AUTHZ_TOKEN", "ci-admin")


def req(method: str, path: str, body=None, headers=None, timeout=20.0):
    h = {"Accept": "application/json", "X-Auth-Token": TOKEN}
    if headers:
        h.update(headers)
    data = None
    if body is not None:
        h["Content-Type"] = "application/json"
        data = json.dumps(body).encode("utf-8")
    r = urllib.request.Request(f"{BASE}{path}", data=data, headers=h, method=method)
    try:
        with urllib.request.urlopen(r, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", "replace")
            try:
                return resp.status, json.loads(raw)
            except Exception:
                return resp.status, raw
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8", "replace")
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, raw


def wait_ready():
    for _ in range(45):
        try:
            with urllib.request.urlopen(f"{BASE}/healthz", timeout=2) as r:
                if r.status == 200:
                    return
        except Exception:
            time.sleep(0.5)
    raise RuntimeError("FastJudge0 did not become healthy in time")


def run_all():
    wait_ready()
    _, cfg = req("GET", "/config_info")
    print(f"Runtime config_info: use_cg={cfg.get('use_cg')}, batch_harness_enabled={cfg.get('batch_harness_enabled')}, workers={cfg.get('workers')}")
    print("[1/4] Testing all 11 native languages...")
    cases = [
        (46, "read x; echo $((x * 2))", "21\n", "42\n"),
        (50, '#include <stdio.h>\nint main(){int x;if(scanf("%d",&x)!=1)return 1;printf("%d\\n",x*2);return 0;}', "21\n", "42\n"),
        (54, '#include <iostream>\nint main(){int x;if(!(std::cin>>x))return 1;std::cout<<(x*2)<<"\\n";}', "21\n", "42\n"),
        (60, 'package main\nimport "fmt"\nfunc main(){var x int;fmt.Scan(&x);fmt.Println(x*2)}', "21\n", "42\n"),
        (62, 'import java.util.*;public class Main{public static void main(String[] a){Scanner s=new Scanner(System.in);System.out.println(s.nextInt()*2);}}', "21\n", "42\n"),
        (63, 'const x=Number(require("fs").readFileSync(0,"utf8").trim());console.log(x*2);', "21\n", "42\n"),
        (68, '<?php $x=intval(trim(fgets(STDIN))); echo ($x*2)."\\n"; ?>', "21\n", "42\n"),
        (71, 'print(int(input()) * 2)', "21\n", "42\n"),
        (73, 'use std::io::{self,Read};fn main(){let mut s=String::new();io::stdin().read_to_string(&mut s).unwrap();let x:i64=s.trim().parse().unwrap();println!("{}",x*2);}', "21\n", "42\n"),
        (74, 'declare function require(name: string): any; const fs = require("fs"); const x: number = Number(fs.readFileSync(0,"utf8").trim()); console.log(x*2);', "21\n", "42\n"),
        (82, 'SELECT 21 * 2;', "", "42\n"),
    ]
    for lang_id, src, stdin, exp in cases:
        st, res = req("POST", "/submissions?base64_encoded=false", {
            "language_id": lang_id,
            "source_code": src,
            "stdin": stdin,
            "expected_output": exp,
            "cpu_time_limit": 5.0,
            "wall_time_limit": 10.0,
            "memory_limit": 512000 if lang_id in (60, 62, 73, 74) else 128000,
        }, timeout=30.0)
        assert st == 201, f"lang {lang_id} HTTP {st}: {res}"
        sid = res["status"]["id"]
        assert sid == 3, f"lang {lang_id} expected Accepted(3), got {res}"
        print(f"  PASS language_id={lang_id}")

    # Wrong Answer + Compile Error check
    _, wa = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 71, "source_code": "print(99)", "expected_output": "42\n"
    })
    assert wa["status"]["id"] == 4, f"Expected WA(4), got {wa}"

    _, ce = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 54, "source_code": "int main() { syntax error"
    })
    assert ce["status"]["id"] == 6, f"Expected CE(6), got {ce}"

    print("[2/4] Adversarial security & sandbox-escape probes...")
    # A. Symlink /proc/1/environ read must NOT leak AUTHN_TOKEN
    _, sym = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 46,
        "source_code": "rm -f _stdout.txt; ln -s /proc/1/environ _stdout.txt; echo OK",
    })
    out_sym = sym.get("stdout") or ""
    assert TOKEN not in out_sym, f"SECRET LEAK via symlink: {out_sym}"
    assert "OK" in out_sym, f"Host FD stdout broken: {sym}"

    # B. FIFO hang attack must NOT hang server (< 3s)
    t0 = time.monotonic()
    _, fifo = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 46,
        "source_code": "rm -f _stdout.txt; mkfifo _stdout.txt; echo DONE",
    }, timeout=8.0)
    assert time.monotonic() - t0 < 5.0, "FIFO attack delayed response"
    assert "DONE" in (fifo.get("stdout") or "")

    # C. /dev/zero symlink OOM attack must NOT hang/OOM
    _, devz = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 46,
        "source_code": "rm -f _stdout.txt; ln -s /dev/zero _stdout.txt; echo SAFE",
    }, timeout=8.0)
    assert "SAFE" in (devz.get("stdout") or "")

    # D. Cross-tenant /tmp persistence probe (run several to hit all pool slots!)
    req("POST", "/submissions?base64_encoded=false", {
        "language_id": 46,
        "source_code": "echo CROSS_TENANT_SECRET > /tmp/leak_probe.txt; echo wrote",
    })
    for _ in range(5):
        _, probe = req("POST", "/submissions?base64_encoded=false", {
            "language_id": 46,
            "source_code": "cat /tmp/leak_probe.txt 2>/dev/null || echo CLEAN",
        })
        assert "CROSS_TENANT_SECRET" not in (probe.get("stdout") or ""), f"/tmp leaked: {probe}"

    # E. Dangerous compiler_options rejected
    _, copts = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 50,
        "source_code": "int main(){return 0;}",
        "compiler_options": "-wrapper /bin/sh,-c,id",
    })
    assert copts["status"]["id"] == 6, f"Expected CE rejection for -wrapper: {copts}"

    print("[3/4] Strict limits, >256KB output, async wait=false, authz DELETE...")
    # F. 0.5s CPU TLE precision (proves no bogus 5s floor!)
    t_tle = time.monotonic()
    _, tle = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 71,
        "source_code": "while True:\n    pass",
        "cpu_time_limit": 0.5,
        "wall_time_limit": 2.0,
    })
    dt_tle = time.monotonic() - t_tle
    assert tle["status"]["id"] == 5, f"Expected TLE(5), got {tle}"
    assert dt_tle < 3.5, f"0.5s TLE took {dt_tle:.2f}s"

    # G. >256KB output accuracy
    _, big = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 71,
        "source_code": "print('A' * 350000)",
        "expected_output": ("A" * 350000) + "\n",
    })
    assert big["status"]["id"] == 3, f">256KB output failed: {big['status']}"

    # H. Async wait=false + DELETE AUTHZ check
    st_async, tok_obj = req("POST", "/submissions?base64_encoded=false&wait=false", {
        "language_id": 71, "source_code": "print(123)"
    })
    assert st_async == 201 and tok_obj["token"].startswith("fj0-"), tok_obj
    tok = tok_obj["token"]
    for _ in range(30):
        _, polled = req("GET", f"/submissions/{tok}?base64_encoded=false")
        if polled["status"]["id"] >= 3:
            assert polled["stdout"] == "123\n"
            break
        time.sleep(0.1)
    else:
        raise AssertionError("async wait=false did not reach terminal status")

    st_del_noauthz, _ = req("DELETE", f"/submissions/{tok}")
    assert st_del_noauthz == 403, f"Expected 403 without AUTHZ_TOKEN, got {st_del_noauthz}"
    st_del_ok, _ = req("DELETE", f"/submissions/{tok}", headers={"X-Auth-User": ADMIN})
    assert st_del_ok == 200

    print("[4/4] MCP 2025-03-26, Prometheus/OpenMetrics, and Python SDK...")
    st_orig, _ = req("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}, headers={"Origin": "https://evil.example"})
    assert st_orig == 403
    _, mcp_init = req("POST", "/mcp", {"jsonrpc": "2.0", "id": 1, "method": "initialize"})
    assert mcp_init["result"]["protocolVersion"] == "2025-03-26"

    _, prom = req("GET", "/metrics/prometheus", headers={"Accept": "text/plain"})
    assert "fastjudge0_submissions_total" in prom
    assert "fastjudge0_batch_latency_ms_sum" in prom

    sdk = FastJudge0Client(BASE, token=TOKEN)
    summary = sdk.grade_test_cases(
        "print(int(input()) + 1)",
        71,
        [{"stdin": "4\n", "expected_output": "5\n"}, {"stdin": "9\n", "expected_output": "10\n"}],
    )
    assert summary["all_passed"] and summary["passed"] == 2

    print("[5/5] v0.6.0 Multi-file (ZIP + inline + ID 89), Zip-Slip, SSRF, SSE, /ui, stop_on_first_failure...")
    # I. Inline files[] with Python import
    st_mf, res_mf = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 71,
        "source_code": "import helper_mod\nprint(helper_mod.mul(int(input()), 3))",
        "stdin": "14\n",
        "expected_output": "42\n",
        "files": [{"path": "helper_mod.py", "content": "def mul(a, b):\n    return a * b\n"}],
    })
    assert st_mf == 201 and res_mf["status"]["id"] == 3, f"inline files failed: {res_mf}"

    # J. additional_files ZIP (Python + Zip-Slip rejection)
    zbuf = io.BytesIO()
    with zipfile.ZipFile(zbuf, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("pkg/math_ops.py", "VALUE = 7\n")
    st_z, res_z = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 71,
        "source_code": "from pkg.math_ops import VALUE\nprint(VALUE * 6)",
        "expected_output": "42\n",
        "additional_files": base64.b64encode(zbuf.getvalue()).decode("ascii"),
    })
    assert st_z == 201 and res_z["status"]["id"] == 3, f"additional_files zip failed: {res_z}"

    slip_buf = io.BytesIO()
    with zipfile.ZipFile(slip_buf, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("../../etc/evil", "pwn")
    st_slip, _ = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 71,
        "source_code": "print(1)",
        "additional_files": base64.b64encode(slip_buf.getvalue()).decode("ascii"),
    })
    assert st_slip == 422, f"Expected 422 for zip-slip, got {st_slip}"

    # K. Judge0 language_id=89 Multi-file compile + run (ELF + #! shebang + symlink block + C++ top-level helper.h cold/warm)
    m89 = io.BytesIO()
    with zipfile.ZipFile(m89, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("compile", "#!/bin/bash\ng++ -O2 main.cpp helper.cpp -o run\n")
        zf.writestr("helper.cpp", "int answer() { return 42; }\n")
        zf.writestr("main.cpp", "#include <iostream>\nint answer();\nint main(){std::cout<<answer()<<\"\\n\";}\n")
    st_89, res_89 = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 89,
        "additional_files": base64.b64encode(m89.getvalue()).decode("ascii"),
        "expected_output": "42\n",
        "cpu_time_limit": 5.0,
        "wall_time_limit": 10.0,
        "memory_limit": 256000,
    }, timeout=30.0)
    assert st_89 == 201 and res_89["status"]["id"] == 3, f"language_id=89 failed: {res_89}"

    # ID 89 with #!/usr/bin/env python3 shebang `run`
    st_89_py, res_89_py = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 89,
        "files": [{"path": "run", "content": "#!/usr/bin/env python3\nprint(42)\n"}],
        "expected_output": "42\n",
    })
    assert st_89_py == 201 and res_89_py["status"]["id"] == 3, f"language_id=89 python shebang failed: {res_89_py}"

    # ID 89 where compile creates symlink `run -> /etc/passwd` must be rejected (no root chmod/open!)
    st_89_sym, res_89_sym = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 89,
        "files": [{"path": "compile", "content": "#!/bin/bash\nrm -f run\nln -s /etc/passwd run\n"}],
    })
    assert st_89_sym == 201 and res_89_sym["status"]["id"] == 6, f"Expected CE(6) for ID 89 symlink run: {res_89_sym}"

    # Compiled C++ (54) with top-level helper.h run twice (cold compile + warm cache hit)
    for run_no in (1, 2):
        st_h, res_h = req("POST", "/submissions?base64_encoded=false", {
            "language_id": 54,
            "source_code": '#include <iostream>\n#include "helper.h"\nint main(){std::cout<<MAGIC<<"\\n";}',
            "files": [{"path": "helper.h", "content": "#define MAGIC 42\n"}],
            "expected_output": "42\n",
        }, timeout=20.0)
        assert st_h == 201 and res_h["status"]["id"] == 3, f"C++ top-level helper.h run {run_no} failed: {res_h}"

    # Compiled Java (62) with nested package pkg/Helper.java (tests recursive compiled artifact copy)
    st_jp, res_jp = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 62,
        "source_code": "import pkg.Helper;\npublic class Main { public static void main(String[] a) { System.out.println(Helper.val()); } }\n",
        "files": [{"path": "pkg/Helper.java", "content": "package pkg;\npublic class Helper { public static int val() { return 42; } }\n"}],
        "expected_output": "42\n",
        "memory_limit": 512000,
    }, timeout=30.0)
    assert st_jp == 201 and res_jp["status"]["id"] == 3, f"Java nested pkg/Helper failed: {res_jp}"

    # L. SSRF callback_url blocked
    st_ssrf, _ = req("POST", "/submissions?base64_encoded=false", {
        "language_id": 71,
        "source_code": "print(1)",
        "callback_url": "http://169.254.169.254/latest/meta-data",
    })
    assert st_ssrf == 422, f"Expected 422 for metadata callback SSRF, got {st_ssrf}"

    # M. Playground /ui (with CSP + X-Frame-Options) + SSE /submissions/stream + cross-program stop_on_first_failure batch
    with urllib.request.urlopen(f"{BASE}/ui", timeout=5) as r_ui:
        assert r_ui.status == 200
        assert r_ui.headers.get("X-Frame-Options") == "DENY", f"Missing X-Frame-Options: {dict(r_ui.headers)}"
        assert "default-src" in (r_ui.headers.get("Content-Security-Policy") or ""), "Missing CSP header on /ui"
        assert "FastJudge0" in r_ui.read().decode("utf-8", "replace")

    sse_req = urllib.request.Request(
        f"{BASE}/submissions/stream?base64_encoded=false",
        data=json.dumps({"language_id": 71, "source_code": "print(42)", "expected_output": "42\n"}).encode("utf-8"),
        headers={"Content-Type": "application/json", "X-Auth-Token": TOKEN},
        method="POST",
    )
    with urllib.request.urlopen(sse_req, timeout=15) as r_sse:
        sse_body = r_sse.read().decode("utf-8", "replace")
        assert "event: status" in sse_body and "event: result" in sse_body and '"id":3' in sse_body, f"Bad SSE: {sse_body}"

    # Different source programs across batch still stop on first failure
    st_stop, stop_res = req("POST", "/submissions/batch?base64_encoded=false&stop_on_first_failure=true", {
        "submissions": [
            {"language_id": 71, "source_code": "print(99)", "expected_output": "42\n"},
            {"language_id": 71, "source_code": "print(42)", "expected_output": "42\n"},
        ]
    })
    assert st_stop == 201 and len(stop_res) == 2
    assert stop_res[0]["status"]["id"] == 4
    assert "Skipped" in (stop_res[1].get("message") or ""), f"stop_on_first_failure did not skip: {stop_res}"

    print("ALL_CI_E2E_SECURITY_TESTS_PASSED")


def write_persist_token(path: str):
    wait_ready()
    st, obj = req("POST", "/submissions?base64_encoded=false&wait=false", {
        "language_id": 71, "source_code": "print(777)", "expected_output": "777\n"
    })
    assert st == 201
    tok = obj["token"]
    for _ in range(30):
        _, res = req("GET", f"/submissions/{tok}?base64_encoded=false")
        if res["status"]["id"] == 3:
            break
        time.sleep(0.1)
    else:
        raise AssertionError("persist token did not settle")
    with open(path, "w", encoding="utf-8") as f:
        f.write(tok)
    print(f"WROTE_PERSIST_TOKEN={tok}")


def verify_persist_token(path: str):
    wait_ready()
    with open(path, "r", encoding="utf-8") as f:
        tok = f.read().strip()
    st, res = req("GET", f"/submissions/{tok}?base64_encoded=false")
    assert st == 200 and res["status"]["id"] == 3 and res["stdout"] == "777\n", f"Token not persisted across restart: {st} {res}"
    print(f"VERIFIED_PERSIST_TOKEN={tok}")


if __name__ == "__main__":
    p = argparse.ArgumentParser()
    p.add_argument("--write-token")
    p.add_argument("--verify-token")
    args = p.parse_args()
    if args.write_token:
        write_persist_token(args.write_token)
    elif args.verify_token:
        verify_persist_token(args.verify_token)
    else:
        run_all()
