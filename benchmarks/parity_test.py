#!/usr/bin/env python3
"""1-to-1 parity verification suite: FastJudge0 vs Stock Judge0 (1.13.1)."""
import argparse
import base64
import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request


def b64e(s: str) -> str:
    return base64.b64encode(s.encode("utf-8")).decode("ascii")


def b64d(s):
    if s is None:
        return ""
    if s == "":
        return ""
    return base64.b64decode(s).decode("utf-8", errors="replace")


def http_req(method, url, token, payload=None):
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("X-Auth-Token", token)
    with urllib.request.urlopen(req, timeout=60) as resp:
        raw = resp.read().decode("utf-8")
        return resp.status, (json.loads(raw) if raw else {})


def submit_batch_wait(base_url, token, subs, b64=True, timeout_s=60):
    encoded = []
    for s in subs:
        item = dict(s)
        if b64:
            for k in ("source_code", "stdin", "expected_output"):
                if k in item and item[k] is not None:
                    item[k] = b64e(item[k])
        encoded.append(item)

    _, res = http_req(
        "POST",
        f"{base_url}/submissions/batch?base64_encoded={'true' if b64 else 'false'}",
        token,
        {"submissions": encoded},
    )

    def ready(r):
        st = (r.get("status") or {}).get("id")
        return st is not None and st >= 3

    if all(ready(r) for r in res):
        return decode_batch(res, b64)

    tokens = [r["token"] for r in res]
    by_tok = {r["token"]: r for r in res}
    deadline = time.monotonic() + timeout_s
    interval = 0.25
    while time.monotonic() < deadline:
        pending = [t for t in tokens if not ready(by_tok[t])]
        if not pending:
            break
        time.sleep(interval)
        interval = min(interval * 1.5, 1.5)
        q = urllib.parse.quote(",".join(pending))
        _, poll = http_req(
            "GET",
            f"{base_url}/submissions/batch?tokens={q}&base64_encoded={'true' if b64 else 'false'}",
            token,
        )
        for row in poll.get("submissions", []):
            if row and row.get("token"):
                by_tok[row["token"]] = row
    ordered = [by_tok[t] for t in tokens]
    return decode_batch(ordered, b64)


def decode_batch(rows, b64):
    if not b64:
        return rows
    out = []
    for r in rows:
        c = dict(r)
        for k in ("stdout", "stderr", "compile_output", "message"):
            if c.get(k) is not None:
                c[k] = b64d(c[k])
        out.append(c)
    return out


def submit_single_wait(base_url, token, sub, b64=False, timeout_s=60):
    _, res = http_req(
        "POST",
        f"{base_url}/submissions/?base64_encoded={'true' if b64 else 'false'}&wait=false",
        token,
        sub,
    )
    st = (res.get("status") or {}).get("id")
    if st is not None and st >= 3:
        return res
    tok = res["token"]
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        time.sleep(0.25)
        _, row = http_req(
            "GET",
            f"{base_url}/submissions/{tok}?base64_encoded={'true' if b64 else 'false'}",
            token,
        )
        st = (row.get("status") or {}).get("id")
        if st is not None and st >= 3:
            return row
    return res


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stock", default="http://127.0.0.1:2358")
    ap.add_argument("--fast", default="http://127.0.0.1:2359")
    ap.add_argument("--token", default="")
    ap.add_argument("--out", default="/tmp/parity_results.json")
    args = ap.parse_args()

    cases = []

    def add(name, subs, check_stdout=True, expected_statuses=None, accepted_fast_statuses=None):
        cases.append((name, subs, check_stdout, expected_statuses, accepted_fast_statuses))

    # 1. Python (71)
    py_sum = "n = int(input())\nprint(n * n)"
    add(
        "python_10_accepted",
        [{"language_id": 71, "source_code": py_sum, "stdin": f"{i}\n", "expected_output": f"{i*i}\n"} for i in range(1, 11)],
        expected_statuses=[3] * 10,
    )
    add(
        "python_wrong_answer",
        [{"language_id": 71, "source_code": "print('999')", "stdin": "", "expected_output": "42\n"}],
        expected_statuses=[4],
    )
    add(
        "python_syntax_error",
        [{"language_id": 71, "source_code": "def broken(:\n  pass", "stdin": "", "expected_output": "1\n"}],
        check_stdout=False,
        expected_statuses=[11],
    )
    add(
        "python_zero_div",
        [{"language_id": 71, "source_code": "print(1 // 0)", "stdin": "", "expected_output": "1\n"}],
        check_stdout=False,
        expected_statuses=[11],
    )
    py_mixed_tle = "n = int(input())\nif n == 0:\n    while True: pass\nprint(n * 2)"
    add(
        "python_mixed_tle_in_batch",
        [
            {"language_id": 71, "source_code": py_mixed_tle, "stdin": "3\n", "expected_output": "6\n", "cpu_time_limit": 1.0, "wall_time_limit": 2.0},
            {"language_id": 71, "source_code": py_mixed_tle, "stdin": "0\n", "expected_output": "0\n", "cpu_time_limit": 1.0, "wall_time_limit": 2.0},
            {"language_id": 71, "source_code": py_mixed_tle, "stdin": "5\n", "expected_output": "10\n", "cpu_time_limit": 1.0, "wall_time_limit": 2.0},
        ],
        expected_statuses=[3, 5, 3],
    )
    add(
        "python_sys_exit_0_and_1",
        [
            {"language_id": 71, "source_code": "import sys\nprint('ok')\nsys.exit(0)", "stdin": "", "expected_output": "ok\n"},
            {"language_id": 71, "source_code": "import sys\nsys.exit(1)", "stdin": "", "expected_output": ""},
        ],
        expected_statuses=[3, 11],
    )
    add(
        "python_utf8",
        [{"language_id": 71, "source_code": "print('नमस्ते 🚀')", "stdin": "", "expected_output": "नमस्ते 🚀\n"}],
        expected_statuses=[3],
    )

    # 2. Java (62)
    java_sq = "import java.util.*;\npublic class Main { public static void main(String[] a){ Scanner s=new Scanner(System.in); int x=s.nextInt(); System.out.println(x*x); }}"
    add(
        "java_10_accepted",
        [{"language_id": 62, "source_code": java_sq, "stdin": f"{i}\n", "expected_output": f"{i*i}\n"} for i in range(1, 11)],
        expected_statuses=[3] * 10,
    )
    add(
        "java_wrong_answer",
        [{"language_id": 62, "source_code": "public class Main { public static void main(String[] a){ System.out.println(1); }}", "stdin": "", "expected_output": "2\n"}],
        expected_statuses=[4],
    )
    add(
        "java_compile_error_batch",
        [{"language_id": 62, "source_code": "public class Main { public static void main(String[] a){ bad syntax }}", "stdin": f"{i}\n", "expected_output": "1\n"} for i in range(5)],
        check_stdout=False,
        expected_statuses=[6] * 5,
    )
    add(
        "java_npe",
        [{"language_id": 62, "source_code": "public class Main { public static void main(String[] a){ String s=null; System.out.println(s.length()); }}", "stdin": "", "expected_output": "0\n"}],
        check_stdout=False,
        expected_statuses=[11],
    )
    java_static = "public class Main { static int c = 0; public static void main(String[] a){ c++; System.out.println(c); }}"
    add(
        "java_static_field_isolation",
        [{"language_id": 62, "source_code": java_static, "stdin": "", "expected_output": "1\n"} for _ in range(5)],
        expected_statuses=[3] * 5,
    )
    add(
        "java_system_exit_0_and_1",
        [
            {"language_id": 62, "source_code": "public class Main { public static void main(String[] a){ System.out.println(\"bye\"); System.exit(0); }}", "stdin": "", "expected_output": "bye\n"},
            {"language_id": 62, "source_code": "public class Main { public static void main(String[] a){ System.exit(1); }}", "stdin": "", "expected_output": ""},
        ],
        expected_statuses=[3, 11],
    )
    java_mixed_tle = "import java.util.*;\npublic class Main { public static void main(String[] a){ int n=new Scanner(System.in).nextInt(); if(n==0){while(true){}} System.out.println(n*3); }}"
    add(
        "java_mixed_tle_fallback",
        [
            {"language_id": 62, "source_code": java_mixed_tle, "stdin": "2\n", "expected_output": "6\n", "cpu_time_limit": 1.0, "wall_time_limit": 1.5},
            {"language_id": 62, "source_code": java_mixed_tle, "stdin": "0\n", "expected_output": "0\n", "cpu_time_limit": 1.0, "wall_time_limit": 1.5},
            {"language_id": 62, "source_code": java_mixed_tle, "stdin": "4\n", "expected_output": "12\n", "cpu_time_limit": 1.0, "wall_time_limit": 1.5},
        ],
        expected_statuses=[3, 5, 3],
    )

    # 3. C++ (54) & C (50)
    cpp_sq = "#include <iostream>\nint main(){ int x; std::cin>>x; std::cout<<x*x<<\"\\n\"; return 0; }"
    add(
        "cpp_10_accepted",
        [{"language_id": 54, "source_code": cpp_sq, "stdin": f"{i}\n", "expected_output": f"{i*i}\n"} for i in range(1, 11)],
        expected_statuses=[3] * 10,
    )
    add(
        "cpp_compile_error",
        [{"language_id": 54, "source_code": "int main(){ undeclared_var; }", "stdin": "", "expected_output": ""}],
        check_stdout=False,
        expected_statuses=[6],
    )
    add(
        "cpp_sigsegv",
        [{"language_id": 54, "source_code": "int main(){ volatile int *p = 0; *p = 1; return 0; }", "stdin": "", "expected_output": ""}],
        check_stdout=False,
        expected_statuses=None,
        accepted_fast_statuses=[7],  # Stock Judge0 bash-wraps ./a.out turning SIGSEGV into NZEC (11); FastJudge0 preserves true SIGSEGV (7)
    )
    add(
        "cpp_tle",
        [{"language_id": 54, "source_code": "int main(){ while(1){} return 0; }", "stdin": "", "expected_output": "", "cpu_time_limit": 1.0, "wall_time_limit": 1.5}],
        check_stdout=False,
        expected_statuses=[5],
    )
    add(
        "c_5_accepted",
        [{"language_id": 50, "source_code": "#include <stdio.h>\nint main(){int x; scanf(\"%d\", &x); printf(\"%d\\n\", x+1); return 0;}", "stdin": f"{i}\n", "expected_output": f"{i+1}\n"} for i in range(5)],
        expected_statuses=[3] * 5,
    )

    # 4. SQL (82), JS (63), Bash (46)
    sql_src = "CREATE TABLE t(x INT); INSERT INTO t VALUES (10),(20); SELECT SUM(x) FROM t;"
    add(
        "sql_accepted_and_wa",
        [
            {"language_id": 82, "source_code": sql_src, "stdin": "", "expected_output": "30\n"},
            {"language_id": 82, "source_code": sql_src, "stdin": "", "expected_output": "99\n"},
        ],
        expected_statuses=[3, 4],
    )
    add(
        "js_accepted_and_wa",
        [
            {"language_id": 63, "source_code": "console.log(6 * 7);", "stdin": "", "expected_output": "42\n"},
            {"language_id": 63, "source_code": "console.log(0);", "stdin": "", "expected_output": "42\n"},
        ],
        expected_statuses=[3, 4],
    )
    add(
        "bash_accepted_and_wa",
        [
            {"language_id": 46, "source_code": "read x; echo $((x * 2))", "stdin": "21\n", "expected_output": "42\n"},
            {"language_id": 46, "source_code": "echo nope", "stdin": "", "expected_output": "42\n"},
        ],
        expected_statuses=[3, 4],
    )

    report = {"tests": [], "passed": 0, "failed": 0}
    for name, subs, check_stdout, exp_st, alt_fast in cases:
        stock_res = submit_batch_wait(args.stock, args.token, subs, b64=True)
        fast_res = submit_batch_wait(args.fast, args.token, subs, b64=True)
        s_st = [r["status"]["id"] for r in stock_res]
        f_st = [r["status"]["id"] for r in fast_res]
        s_out = [(r.get("stdout") or "").rstrip() for r in stock_res]
        f_out = [(r.get("stdout") or "").rstrip() for r in fast_res]

        if alt_fast is not None:
            ok = (f_st == alt_fast and all(x in (7, 11) for x in s_st))
        else:
            ok = (s_st == f_st)
            if exp_st is not None:
                ok = ok and (f_st == exp_st)
        if check_stdout:
            ok = ok and (s_out == f_out)

        entry = {
            "name": name,
            "pass": ok,
            "cases": len(subs),
            "stock_statuses": s_st,
            "fast_statuses": f_st,
            "stdout_match": (s_out == f_out) if check_stdout else "skipped",
        }
        report["tests"].append(entry)
        if ok:
            report["passed"] += 1
        else:
            report["failed"] += 1
            entry["stock_out"] = s_out
            entry["fast_out"] = f_out
        print(f"[{'PASS' if ok else 'FAIL'}] {name}: stock={s_st} fast={f_st}", flush=True)

    # 5. Wire format tests: RunCustomCode + GET + DELETE + rare-language proxy (PHP 68)
    wire_checks = []
    rc = submit_single_wait(
        args.fast,
        args.token,
        {"language_id": "71", "source_code": "print(input().upper())", "stdin": "hello"},
        b64=False,
    )
    rc_tok = rc.get("token", "")
    _, get_res = http_req("GET", f"{args.fast}/submissions/{rc_tok}?base64_encoded=false", args.token)
    del_st, _ = http_req("DELETE", f"{args.fast}/submissions/{rc_tok}", args.token)
    rc_ok = (rc.get("status", {}).get("id") == 3 and (rc.get("stdout") or "").strip() == "HELLO" and get_res.get("token") == rc_tok and del_st == 200)
    wire_checks.append(("run_custom_code_get_delete", rc_ok))

    # Rare language proxy (PHP 68 -> Stock Judge0)
    php_fast = submit_single_wait(
        args.fast,
        args.token,
        {"language_id": 68, "source_code": "<?php echo \"php_ok\\n\";", "stdin": ""},
        b64=False,
    )
    php_ok = (php_fast.get("status", {}).get("id") == 3 and (php_fast.get("stdout") or "").strip() == "php_ok")
    wire_checks.append(("rare_language_proxy_php68", php_ok))

    for cname, cok in wire_checks:
        report["tests"].append({"name": cname, "pass": cok, "cases": 1})
        if cok:
            report["passed"] += 1
        else:
            report["failed"] += 1
        print(f"[{'PASS' if cok else 'FAIL'}] {cname}", flush=True)

    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2)
    print(f"\nTOTAL: passed={report['passed']} failed={report['failed']}")
    sys.exit(0 if report["failed"] == 0 else 1)


if __name__ == "__main__":
    main()
