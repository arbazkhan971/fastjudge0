#!/usr/bin/env python3
"""Head-to-head AMD64 benchmark & crash-recovery validator: Stock Judge0 vs FastJudge0."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
import os
import signal
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.request


def b64e(s: str) -> str:
    return base64.b64encode(s.encode("utf-8")).decode("ascii")


def pct(vals, p):
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = min(len(s) - 1, int(round((p / 100.0) * (len(s) - 1))))
    return round(s[idx], 3)


def make_python_code(variant: int) -> str:
    return f"""import sys
n = int(sys.stdin.readline().strip())
arr = [((i * 1103515245 + {variant + 12345}) & 0xFFFF) for i in range(n)]
arr.sort()
print(arr[0] ^ arr[-1])
"""


def make_java_code(variant: int) -> str:
    return f"""import java.util.*;
public class Main {{
    public static void main(String[] args) {{
        Scanner sc = new Scanner(System.in);
        int n = sc.nextInt();
        int[] a = new int[n];
        for (int i = 0; i < n; i++) a[i] = ((i * 1103515 + {variant + 12345}) & 0xFFFF);
        Arrays.sort(a);
        System.out.println(a[0] ^ a[n - 1]);
    }}
}}
"""


def make_cpp_code(variant: int) -> str:
    return f"""#include <algorithm>
#include <iostream>
#include <vector>
int main() {{
    int n; std::cin >> n;
    std::vector<int> a(n);
    for (int i = 0; i < n; ++i) a[i] = ((i * 1103515 + {variant + 12345}) & 0xFFFF);
    std::sort(a.begin(), a.end());
    std::cout << (a[0] ^ a[n - 1]) << "\\n";
    return 0;
}}
"""


def http_req(method, url, token, payload=None):
    data = None if payload is None else json.dumps(payload).encode("utf-8")
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("X-Auth-Token", token)
    with urllib.request.urlopen(req, timeout=90) as resp:
        raw = resp.read().decode("utf-8")
        return resp.status, (json.loads(raw) if raw else {})


def submit_batch(base_url, token, subs, poll_timeout_s=90.0):
    t0 = time.monotonic()
    _, res = http_req(
        "POST",
        f"{base_url}/submissions/batch?base64_encoded=true",
        token,
        {"submissions": subs},
    )

    def ready(r):
        st = (r.get("status") or {}).get("id")
        return st is not None and st >= 3

    if all(ready(r) for r in res):
        return time.monotonic() - t0, [r["status"]["id"] for r in res]

    tokens = [r["token"] for r in res]
    by_tok = {r["token"]: r for r in res}
    deadline = t0 + poll_timeout_s
    interval = 0.25
    while time.monotonic() < deadline:
        pending = [t for t in tokens if not ready(by_tok[t])]
        if not pending:
            break
        time.sleep(interval)
        interval = min(interval * 1.5, 1.5)
        q = urllib.parse.quote(",".join(pending))
        _, poll = http_req("GET", f"{base_url}/submissions/batch?tokens={q}&base64_encoded=true", token)
        for row in poll.get("submissions", []):
            if row and row.get("token"):
                by_tok[row["token"]] = row

    lat = time.monotonic() - t0
    statuses = [((by_tok[t].get("status") or {}).get("id") or 0) for t in tokens]
    return lat, statuses


def build_batch(lang_id: int, variant: int, cases: int = 10, compile_err: bool = False):
    if lang_id == 71:
        code = make_python_code(variant)
    elif lang_id == 62:
        code = "public class Main { broken }" if compile_err else make_java_code(variant)
    elif lang_id == 54:
        code = make_cpp_code(variant)
    else:
        raise ValueError(lang_id)
    src_b64 = b64e(code)
    subs = []
    for c in range(cases):
        n = 50 + ((variant * 13 + c * 7) % 100)
        subs.append({
            "language_id": lang_id,
            "source_code": src_b64,
            "stdin": b64e(f"{n}\n"),
        })
    return subs


def read_cpu_stat():
    with open("/proc/stat") as f:
        parts = [int(x) for x in f.readline().split()[1:8]]
    idle = parts[3] + parts[4]
    total = sum(parts)
    return idle, total


class TelemetrySampler:
    def __init__(self, target: str, token: str, redis_pw: str = ""):
        self.target = target  # "stock" or "fast"
        self.token = token
        self.redis_pw = redis_pw
        self.stop_evt = threading.Event()
        self.cpu_samples = []
        self.queue_depths = []
        self.queue_ages = []
        self.thread = threading.Thread(target=self._loop, daemon=True)

    def start(self):
        self.thread.start()

    def stop(self):
        self.stop_evt.set()
        self.thread.join(timeout=5)

    def _loop(self):
        prev_idle, prev_total = read_cpu_stat()
        while not self.stop_evt.is_set():
            time.sleep(0.5)
            idle, total = read_cpu_stat()
            di, dt = idle - prev_idle, total - prev_total
            prev_idle, prev_total = idle, total
            if dt > 0:
                self.cpu_samples.append(round(100.0 * (1.0 - di / dt), 2))
            if self.target == "stock":
                try:
                    q_out = subprocess.check_output(
                        ["docker", "exec", "judge0-test-redis-1", "redis-cli", "-a", self.redis_pw, "--no-auth-warning", "LLEN", "resque:queue:1.13.1"],
                        stderr=subprocess.DEVNULL, text=True, timeout=2
                    ).strip()
                    self.queue_depths.append(int(q_out))
                except Exception:
                    pass
                try:
                    age_out = subprocess.check_output(
                        ["docker", "exec", "judge0-test-db-1", "psql", "-U", "judge0", "-d", "judge0", "-t", "-A", "-c",
                         "SELECT COALESCE(ROUND(EXTRACT(EPOCH FROM (NOW() - MIN(created_at)))::numeric, 3), 0) FROM submissions WHERE status_id = 1;"],
                        stderr=subprocess.DEVNULL, text=True, timeout=2
                    ).strip()
                    self.queue_ages.append(float(age_out))
                except Exception:
                    pass
            else:
                try:
                    _, wk = http_req("GET", "http://127.0.0.1:2359/workers", self.token)
                    self.queue_depths.append(int(wk[0].get("size", 0)))
                except Exception:
                    pass


def run_burst(name, base_url, token, batches, telemetry: TelemetrySampler, max_workers=32):
    telemetry.start()
    t0 = time.monotonic()
    lats = []
    status_counts = {}
    errors = 0
    with ThreadPoolExecutor(max_workers=max_workers) as ex:
        futs = [ex.submit(submit_batch, base_url, token, b) for b in batches]
        for f in as_completed(futs):
            try:
                lat, sts = f.result()
                lats.append(lat)
                for s in sts:
                    status_counts[str(s)] = status_counts.get(str(s), 0) + 1
            except Exception:
                errors += 1
    elapsed = time.monotonic() - t0
    telemetry.stop()
    total_jobs = sum(len(b) for b in batches)
    spm = round((total_jobs / elapsed) * 60.0, 1)
    res = {
        "name": name,
        "total_cases": total_jobs,
        "batches": len(batches),
        "elapsed_s": round(elapsed, 2),
        "throughput_per_min": spm,
        "latency_s": {
            "p50": pct(lats, 50),
            "p95": pct(lats, 95),
            "p99": pct(lats, 99),
            "max": round(max(lats) if lats else 0.0, 3),
        },
        "cpu_pct": {
            "avg": round(sum(telemetry.cpu_samples) / max(len(telemetry.cpu_samples), 1), 1),
            "peak": max(telemetry.cpu_samples) if telemetry.cpu_samples else 0.0,
        },
        "peak_queue_depth": max(telemetry.queue_depths) if telemetry.queue_depths else 0,
        "queue_age_s": {
            "p95": pct(telemetry.queue_ages, 95),
            "max": max(telemetry.queue_ages) if telemetry.queue_ages else 0.0,
        },
        "status_counts": status_counts,
        "errors": errors,
    }
    print(json.dumps(res), flush=True)
    return res


def crash_container_pid1(name: str):
    """Send host-level SIGKILL to container PID 1 so Docker restart=always triggers."""
    pid = int(subprocess.check_output(["docker", "inspect", "-f", "{{.State.Pid}}", name], text=True).strip())
    if pid > 0:
        os.kill(pid, signal.SIGKILL)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--mode", choices=["stock", "stock-crash-only", "fast"], required=True)
    ap.add_argument("--token", default="")
    ap.add_argument("--redis-pw", default="")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    out = {"mode": args.mode, "scenarios": []}
    if args.mode in ("stock", "stock-crash-only"):
        base = "http://127.0.0.1:2358"
        if args.mode == "stock":
            for label, lang_id, ce_every in [("stock_py71_300", 71, 0), ("stock_java62_300", 62, 10), ("stock_cpp54_300", 54, 0)]:
                batches = [build_batch(lang_id, i, 10, compile_err=(ce_every > 0 and i % ce_every == 9)) for i in range(30)]
                tel = TelemetrySampler("stock", args.token, args.redis_pw)
                out["scenarios"].append(run_burst(label, base, args.token, batches, tel, max_workers=30))
                time.sleep(3)

        # 5A: Kill 2 active Resque worker child PIDs inside judge0-test-workers-1
        subprocess.check_call(
            ["docker", "exec", "judge0-test-db-1", "psql", "-U", "judge0", "-d", "judge0", "-c", "DELETE FROM submissions;"],
            stdout=subprocess.DEVNULL,
        )
        child_batches = [build_batch(62 if i % 2 == 0 else 71, 2000 + i, 10) for i in range(12)]
        child_res = {"completed": 0, "errors": 0, "statuses": {}}
        c_lock = threading.Lock()

        def send_child(b):
            try:
                _, sts = submit_batch(base, args.token, b, poll_timeout_s=35.0)
                with c_lock:
                    child_res["completed"] += len(sts)
                    for s in sts:
                        child_res["statuses"][str(s)] = child_res["statuses"].get(str(s), 0) + 1
            except Exception:
                with c_lock:
                    child_res["errors"] += 1

        t_c0 = time.monotonic()
        with ThreadPoolExecutor(max_workers=12) as ex:
            cfuts = [ex.submit(send_child, b) for b in child_batches]
            for _ in range(40):
                proc = int(subprocess.check_output(
                    ["docker", "exec", "judge0-test-db-1", "psql", "-U", "judge0", "-d", "judge0", "-t", "-A", "-c",
                     "SELECT COUNT(*) FROM submissions WHERE status_id = 2;"], text=True).strip())
                if proc >= 6 or time.monotonic() - t_c0 > 6.0:
                    break
                time.sleep(0.2)
            # Kill 2 forked Resque worker processes
            pids_out = subprocess.check_output(
                ["docker", "exec", "judge0-test-workers-1", "sh", "-c",
                 "pgrep -f 'Processing 1.13.1 since' | head -n 2 || true"], text=True
            ).split()
            for p in pids_out:
                subprocess.call(["docker", "exec", "judge0-test-workers-1", "kill", "-9", p])
            for f in cfuts:
                f.result()
        child_orphans = int(subprocess.check_output(
            ["docker", "exec", "judge0-test-db-1", "psql", "-U", "judge0", "-d", "judge0", "-t", "-A", "-c",
             "SELECT COUNT(*) FROM submissions WHERE status_id IN (1,2);"], text=True).strip())
        worker_count_after_child_kill = int(subprocess.check_output(
            ["docker", "exec", "judge0-test-workers-1", "sh", "-c",
             "pgrep -fc 'Waiting for 1.13.1|Processing 1.13.1' || true"], text=True).strip())
        child_kill_info = {
            "killed_worker_pids": len(pids_out),
            "worker_procs_after_drain": worker_count_after_child_kill,
            "drain_s": round(time.monotonic() - t_c0, 2),
            "orphaned_jobs": child_orphans,
            "client_results": child_res,
        }
        print("STOCK_CHILD_KILL=" + json.dumps(child_kill_info), flush=True)

        # 5B: Full container PID-1 SIGKILL crash & auto-restart recovery
        subprocess.check_call(
            ["docker", "exec", "judge0-test-db-1", "psql", "-U", "judge0", "-d", "judge0", "-c", "DELETE FROM submissions;"],
            stdout=subprocess.DEVNULL,
        )
        mix_batches = [build_batch(62 if i % 2 == 0 else 71, 1000 + i, 10) for i in range(16)]
        res_map = {"completed": 0, "errors": 0, "statuses": {}}
        lock = threading.Lock()
        kill_info = {}

        def send_one(b):
            try:
                _, sts = submit_batch(base, args.token, b, poll_timeout_s=35.0)
                with lock:
                    res_map["completed"] += len(sts)
                    for s in sts:
                        res_map["statuses"][str(s)] = res_map["statuses"].get(str(s), 0) + 1
            except Exception:
                with lock:
                    res_map["errors"] += 1

        t_start = time.monotonic()
        with ThreadPoolExecutor(max_workers=16) as ex:
            futs = [ex.submit(send_one, b) for b in mix_batches]
            for _ in range(40):
                proc = int(subprocess.check_output(
                    ["docker", "exec", "judge0-test-db-1", "psql", "-U", "judge0", "-d", "judge0", "-t", "-A", "-c",
                     "SELECT COUNT(*) FROM submissions WHERE status_id = 2;"], text=True).strip())
                if proc >= 6 or time.monotonic() - t_start > 6.0:
                    break
                time.sleep(0.2)
            t_kill = time.monotonic()
            crash_container_pid1("judge0-test-workers-1")
            kill_info["kill_elapsed_s"] = round(t_kill - t_start, 2)
            for _ in range(300):
                st = subprocess.check_output(["docker", "inspect", "-f", "{{.State.Running}}", "judge0-test-workers-1"], text=True).strip()
                if st == "true":
                    kill_info["container_up_s"] = round(time.monotonic() - t_kill, 2)
                    break
                time.sleep(0.1)
            for _ in range(60):
                _, r_sm = submit_batch(base, args.token, build_batch(71, 9999, 1), poll_timeout_s=15.0)
                if r_sm == [3]:
                    kill_info["first_verdict_after_kill_s"] = round(time.monotonic() - t_kill, 2)
                    break
                time.sleep(0.5)
            for f in futs:
                f.result()
        kill_info["drain_s"] = round(time.monotonic() - t_start, 2)
        orphans = int(subprocess.check_output(
            ["docker", "exec", "judge0-test-db-1", "psql", "-U", "judge0", "-d", "judge0", "-t", "-A", "-c",
             "SELECT COUNT(*) FROM submissions WHERE status_id IN (1,2) AND created_at < NOW() - INTERVAL '10 seconds';"], text=True).strip())
        kill_info["orphaned_in_queue_or_processing"] = orphans
        kill_info["client_results"] = res_map
        out["interruption_recovery"] = {"child_worker_kill": child_kill_info, "full_container_crash": kill_info}
        print("STOCK_CONTAINER_CRASH=" + json.dumps(kill_info), flush=True)
    else:
        base = "http://127.0.0.1:2359"
        # 1. Python 2,000 unique jobs (0% cache)
        py_batches = [build_batch(71, 2000 + i, 10) for i in range(200)]
        out["scenarios"].append(run_burst("fast_py71_2000_unique", base, args.token, py_batches, TelemetrySampler("fast", args.token), max_workers=48))
        time.sleep(2)

        # 2. Java 1,000 unique jobs (0% cache)
        java_uniq = [build_batch(62, 3000 + i, 10) for i in range(100)]
        out["scenarios"].append(run_burst("fast_java62_1000_unique", base, args.token, java_uniq, TelemetrySampler("fast", args.token), max_workers=48))
        time.sleep(2)

        # 3. Java 2,000 exam-realistic (40% repeated starter/template programs)
        java_mix = [build_batch(62, (4000 + (i % 10)) if i % 5 < 2 else (5000 + i), 10) for i in range(200)]
        out["scenarios"].append(run_burst("fast_java62_2000_exam_mix", base, args.token, java_mix, TelemetrySampler("fast", args.token), max_workers=48))
        time.sleep(2)

        # 4. C++ 1,000 unique jobs (0% cache)
        cpp_uniq = [build_batch(54, 6000 + i, 10) for i in range(100)]
        out["scenarios"].append(run_burst("fast_cpp54_1000_unique", base, args.token, cpp_uniq, TelemetrySampler("fast", args.token), max_workers=48))
        time.sleep(2)

        # 5. Sustained 45s Mixed Exam Surge (51% Java, 44% Py, 5% C++, 40% repeated code matching today's slot)
        tel = TelemetrySampler("fast", args.token)
        tel.start()
        t0 = time.monotonic()
        lats = []
        status_counts = {}
        errors = 0
        seq = 0
        seq_lock = threading.Lock()
        end_at = t0 + 45.0

        def next_batch():
            nonlocal seq
            with seq_lock:
                i = seq
                seq += 1
            m = i % 100
            lang = 62 if m < 51 else (71 if m < 95 else 54)
            var = (7000 + (i % 25)) if (i % 5 < 2) else (8000 + i)
            return build_batch(lang, var, 10)

        def worker_loop():
            nonlocal errors
            local_lats = []
            local_sts = {}
            while time.monotonic() < end_at:
                try:
                    lat, sts = submit_batch(base, args.token, next_batch())
                    local_lats.append(lat)
                    for s in sts:
                        local_sts[str(s)] = local_sts.get(str(s), 0) + 1
                except Exception:
                    errors += 1
            return local_lats, local_sts

        with ThreadPoolExecutor(max_workers=32) as ex:
            for ll, ls in [f.result() for f in [ex.submit(worker_loop) for _ in range(32)]]:
                lats.extend(ll)
                for k, v in ls.items():
                    status_counts[k] = status_counts.get(k, 0) + v
        elapsed = time.monotonic() - t0
        tel.stop()
        total_cases = sum(status_counts.values())
        surge_res = {
            "name": "fast_sustained_45s_exam_surge",
            "total_cases": total_cases,
            "batches": len(lats),
            "elapsed_s": round(elapsed, 2),
            "throughput_per_min": round((total_cases / elapsed) * 60.0, 1),
            "latency_s": {
                "p50": pct(lats, 50),
                "p95": pct(lats, 95),
                "p99": pct(lats, 99),
                "max": round(max(lats) if lats else 0.0, 3),
            },
            "cpu_pct": {
                "avg": round(sum(tel.cpu_samples) / max(len(tel.cpu_samples), 1), 1),
                "peak": max(tel.cpu_samples) if tel.cpu_samples else 0.0,
            },
            "peak_queue_depth": max(tel.queue_depths) if tel.queue_depths else 0,
            "status_counts": status_counts,
            "errors": errors,
        }
        print(json.dumps(surge_res), flush=True)
        out["scenarios"].append(surge_res)

        # 6. Crash & restart recovery of fastjudge0 container (PID-1 OS SIGKILL so Docker restart=always triggers)
        t_kill = time.monotonic()
        crash_container_pid1("fastjudge0")
        health_s = -1.0
        for _ in range(300):
            try:
                st_code, _ = http_req("GET", "http://127.0.0.1:2359/healthz", args.token)
                if st_code == 200:
                    health_s = round(time.monotonic() - t_kill, 3)
                    break
            except Exception:
                pass
            time.sleep(0.05)
        _, sm_py = submit_batch(base, args.token, build_batch(71, 9991, 1))
        _, sm_ja = submit_batch(base, args.token, build_batch(62, 9992, 1))
        _, sm_cp = submit_batch(base, args.token, build_batch(54, 9993, 1))
        full_recovery_s = round(time.monotonic() - t_kill, 3)
        out["interruption_recovery"] = {
            "healthz_200_s": health_s,
            "first_py_java_cpp_verdict_s": full_recovery_s,
            "post_recovery_ok": (sm_py == [3] and sm_ja == [3] and sm_cp == [3]),
        }

    with open(args.out, "w", encoding="utf-8") as f:
        json.dump(out, f, indent=2)


if __name__ == "__main__":
    main()
