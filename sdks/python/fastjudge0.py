"""Zero-dependency Python SDK for FastJudge0."""

from __future__ import annotations

import base64
import json
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from typing import Any, Dict, Iterable, List, Optional, Sequence


NATIVE_LANGUAGES: Dict[str, int] = {
    "bash": 46,
    "c": 50,
    "cpp": 54,
    "go": 60,
    "java": 62,
    "javascript": 63,
    "php": 68,
    "python": 71,
    "rust": 73,
    "typescript": 74,
    "sql": 82,
}


@dataclass
class TestCase:
    stdin: str = ""
    expected_output: Optional[str] = None


class FastJudge0Error(RuntimeError):
    """Raised when the FastJudge0 server returns an error status."""

    def __init__(self, status: int, body: str) -> None:
        super().__init__(f"FastJudge0 HTTP {status}: {body}")
        self.status = status
        self.body = body


class FastJudge0Client:
    """Tiny stdlib-only client for any Judge0 or FastJudge0 endpoint."""

    def __init__(
        self,
        base_url: str = "http://localhost:2358",
        token: Optional[str] = None,
        authn_header: str = "X-Auth-Token",
        timeout: float = 60.0,
    ) -> None:
        self.base_url = base_url.rstrip("/")
        self.token = token
        self.authn_header = authn_header
        self.timeout = timeout

    def _request(
        self,
        method: str,
        path: str,
        payload: Optional[Any] = None,
        extra_headers: Optional[Dict[str, str]] = None,
    ) -> Any:
        headers: Dict[str, str] = {"Accept": "application/json"}
        if self.token:
            headers[self.authn_header] = self.token
        if extra_headers:
            headers.update(extra_headers)
        data: Optional[bytes] = None
        if payload is not None:
            headers["Content-Type"] = "application/json"
            data = json.dumps(payload).encode("utf-8")
        req = urllib.request.Request(
            f"{self.base_url}{path}", data=data, headers=headers, method=method
        )
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                raw = resp.read().decode("utf-8")
                ctype = resp.headers.get("Content-Type", "")
                if "application/json" in ctype or raw.startswith(("{", "[")):
                    return json.loads(raw)
                return raw
        except urllib.error.HTTPError as exc:
            raise FastJudge0Error(exc.code, exc.read().decode("utf-8", "replace")) from exc

    def health(self) -> Dict[str, Any]:
        return self._request("GET", "/healthz")

    def languages(self) -> List[Dict[str, Any]]:
        return self._request("GET", "/languages")

    def metrics(self, prometheus: bool = False) -> Any:
        if prometheus:
            return self._request("GET", "/metrics/prometheus", extra_headers={"Accept": "text/plain"})
        return self._request("GET", "/metrics")

    def execute(
        self,
        source_code: str,
        language_id: int,
        stdin: str = "",
        expected_output: Optional[str] = None,
        cpu_time_limit: float = 5.0,
        wall_time_limit: float = 10.0,
        memory_limit: int = 128_000,
        redirect_stderr_to_stdout: bool = False,
        base64_encoded: bool = False,
        wait: bool = True,
    ) -> Dict[str, Any]:
        body: Dict[str, Any] = {
            "language_id": language_id,
            "source_code": _b64(source_code) if base64_encoded else source_code,
            "stdin": _b64(stdin) if base64_encoded else stdin,
            "cpu_time_limit": cpu_time_limit,
            "wall_time_limit": wall_time_limit,
            "memory_limit": memory_limit,
            "redirect_stderr_to_stdout": redirect_stderr_to_stdout,
        }
        if expected_output is not None:
            body["expected_output"] = _b64(expected_output) if base64_encoded else expected_output
        qs = urllib.parse.urlencode(
            {
                "base64_encoded": str(base64_encoded).lower(),
                "wait": str(wait).lower(),
            }
        )
        return self._request("POST", f"/submissions?{qs}", payload=body)

    def execute_batch(
        self,
        submissions: Sequence[Dict[str, Any]],
        wait: bool = True,
        base64_encoded: bool = False,
    ) -> List[Dict[str, Any]]:
        qs = urllib.parse.urlencode(
            {
                "base64_encoded": str(base64_encoded).lower(),
                "wait": str(wait).lower(),
            }
        )
        return self._request("POST", f"/submissions/batch?{qs}", payload={"submissions": list(submissions)})

    def grade_test_cases(
        self,
        source_code: str,
        language_id: int,
        test_cases: Iterable[TestCase | Dict[str, Any]],
        cpu_time_limit: float = 5.0,
        wall_time_limit: float = 10.0,
        memory_limit: int = 128_000,
    ) -> Dict[str, Any]:
        """Compile once & grade all test cases in one isolate batch."""
        payloads: List[Dict[str, Any]] = []
        for tc in test_cases:
            stdin = tc.stdin if isinstance(tc, TestCase) else str(tc.get("stdin", ""))
            expected = tc.expected_output if isinstance(tc, TestCase) else tc.get("expected_output")
            item: Dict[str, Any] = {
                "language_id": language_id,
                "source_code": source_code,
                "stdin": stdin,
                "cpu_time_limit": cpu_time_limit,
                "wall_time_limit": wall_time_limit,
                "memory_limit": memory_limit,
            }
            if expected is not None:
                item["expected_output"] = expected
            payloads.append(item)

        results = self.execute_batch(payloads, wait=True)
        passed = sum(1 for r in results if (r.get("status") or {}).get("id") == 3)
        return {
            "passed": passed,
            "total": len(results),
            "all_passed": passed == len(results),
            "results": results,
        }


def _b64(text: str) -> str:
    return base64.b64encode(text.encode("utf-8")).decode("ascii")
