#!/usr/bin/env python3
"""Example RLVR / coding-agent batch reward evaluator using FastJudge0.

Demonstrates grading multiple candidate LLM completions against unit tests in parallel
and computing pass-rate rewards (0.0 .. 1.0) at high throughput.
"""
import base64
from concurrent.futures import ThreadPoolExecutor
import json
import os
import time
import urllib.request

BASE_URL = os.environ.get("FASTJUDGE0_URL", "http://127.0.0.1:2358").rstrip("/")
TOKEN = os.environ.get("FASTJUDGE0_TOKEN", "").strip()


def b64e(s: str) -> str:
    return base64.b64encode(s.encode("utf-8")).decode("ascii")


def grade_candidate(language_id: int, code: str, cases: list) -> float:
    subs = [
        {
            "language_id": language_id,
            "source_code": b64e(code),
            "stdin": b64e(c["stdin"]),
            "expected_output": b64e(c["expected"]),
            "cpu_time_limit": 2.0,
            "wall_time_limit": 4.0,
        }
        for c in cases
    ]
    req = urllib.request.Request(
        f"{BASE_URL}/submissions/batch?base64_encoded=true",
        data=json.dumps({"submissions": subs}).encode("utf-8"),
        method="POST",
    )
    req.add_header("Content-Type", "application/json")
    if TOKEN:
        req.add_header("X-Auth-Token", TOKEN)
    with urllib.request.urlopen(req, timeout=30) as resp:
        rows = json.loads(resp.read().decode("utf-8"))
    passed = sum(1 for r in rows if (r.get("status") or {}).get("id") == 3)
    return passed / max(len(cases), 1)


def main():
    cases = [{"stdin": f"{i}\n", "expected": f"{i * i}\n"} for i in range(1, 11)]
    candidates = [
        (71, "print(int(input()) ** 2)"),
        (71, "print(int(input()) + 1)"),
        (54, '#include <iostream>\nint main(){int x;std::cin>>x;std::cout<<x*x<<"\\n";}'),
        (62, "import java.util.*;public class Main{public static void main(String[]a){int x=new Scanner(System.in).nextInt();System.out.println(x*x);}}"),
    ]
    t0 = time.monotonic()
    with ThreadPoolExecutor(max_workers=8) as ex:
        rewards = list(ex.map(lambda c: grade_candidate(c[0], c[1], cases), candidates))
    dt = time.monotonic() - t0
    print(f"Graded {len(candidates)} rollouts ({len(candidates) * len(cases)} cases) in {dt:.3f}s")
    for idx, r in enumerate(rewards):
        print(f"  candidate[{idx}] reward={r:.2f}")


if __name__ == "__main__":
    main()
