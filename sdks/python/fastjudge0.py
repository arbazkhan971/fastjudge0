"""Zero-dependency Python SDK for FastJudge0 and Judge0 servers."""

from __future__ import annotations

import base64
import json
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from typing import Any, Dict, Iterable, Iterator, List, Optional, Sequence

__version__ = "0.6.0"
__all__ = [
    "NATIVE_LANGUAGES",
    "TestCase",
    "FastJudge0Error",
    "FastJudge0Client",
    "__version__",
]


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
    "multi_file": 89,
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
            err_body = exc.read().decode("utf-8", "replace")
            exc.close()
            raise FastJudge0Error(exc.code, err_body) from exc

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
        source_code: str = "",
        language_id: int = 71,
        stdin: str = "",
        expected_output: Optional[str] = None,
        cpu_time_limit: float = 5.0,
        wall_time_limit: float = 10.0,
        memory_limit: int = 128_000,
        redirect_stderr_to_stdout: bool = False,
        base64_encoded: bool = False,
        wait: bool = True,
        additional_files: Optional[str] = None,
        files: Optional[Sequence[Dict[str, str]]] = None,
        callback_url: Optional[str] = None,
        compiler_options: Optional[str] = None,
        command_line_arguments: Optional[str] = None,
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
        if additional_files is not None:
            body["additional_files"] = additional_files
        if files is not None:
            body["files"] = [dict(f) for f in files]
        if callback_url is not None:
            body["callback_url"] = callback_url
        if compiler_options is not None:
            body["compiler_options"] = compiler_options
        if command_line_arguments is not None:
            body["command_line_arguments"] = command_line_arguments
        qs = urllib.parse.urlencode(
            {
                "base64_encoded": str(base64_encoded).lower(),
                "wait": str(wait).lower(),
            }
        )
        return self._request("POST", f"/submissions?{qs}", payload=body)

    def get_submission(self, token: str, base64_encoded: bool = False) -> Dict[str, Any]:
        qs = urllib.parse.urlencode({"base64_encoded": str(base64_encoded).lower()})
        safe_token = urllib.parse.quote(token, safe="")
        return self._request("GET", f"/submissions/{safe_token}?{qs}")

    def delete_submission(
        self,
        token: str,
        authz_token: Optional[str] = None,
        authz_header: str = "X-Auth-User",
    ) -> Dict[str, Any]:
        safe_token = urllib.parse.quote(token, safe="")
        extra: Optional[Dict[str, str]] = (
            {authz_header: authz_token} if authz_token is not None else None
        )
        return self._request("DELETE", f"/submissions/{safe_token}", extra_headers=extra)

    def stream(
        self,
        source_code: str = "",
        language_id: int = 71,
        stdin: str = "",
        expected_output: Optional[str] = None,
        cpu_time_limit: float = 5.0,
        wall_time_limit: float = 10.0,
        memory_limit: int = 128_000,
        redirect_stderr_to_stdout: bool = False,
        additional_files: Optional[str] = None,
        files: Optional[Sequence[Dict[str, str]]] = None,
    ) -> Iterator[Dict[str, Any]]:
        """Execute a submission over SSE (`POST /submissions/stream`) and yield status/result events."""
        body: Dict[str, Any] = {
            "language_id": language_id,
            "source_code": source_code,
            "stdin": stdin,
            "cpu_time_limit": cpu_time_limit,
            "wall_time_limit": wall_time_limit,
            "memory_limit": memory_limit,
            "redirect_stderr_to_stdout": redirect_stderr_to_stdout,
        }
        if expected_output is not None:
            body["expected_output"] = expected_output
        if additional_files is not None:
            body["additional_files"] = additional_files
        if files is not None:
            body["files"] = [dict(f) for f in files]

        headers: Dict[str, str] = {
            "Accept": "text/event-stream",
            "Content-Type": "application/json",
        }
        if self.token:
            headers[self.authn_header] = self.token
        req = urllib.request.Request(
            f"{self.base_url}/submissions/stream?base64_encoded=false",
            data=json.dumps(body).encode("utf-8"),
            headers=headers,
            method="POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=self.timeout) as resp:
                event_name = "message"
                data_lines: List[str] = []
                for raw_line in resp:
                    line = raw_line.decode("utf-8", "replace").rstrip("\r\n")
                    if not line:
                        if data_lines:
                            raw_data = "\n".join(data_lines)
                            try:
                                parsed: Any = json.loads(raw_data)
                            except json.JSONDecodeError:
                                parsed = raw_data
                            yield {"event": event_name, "data": parsed}
                            event_name = "message"
                            data_lines = []
                        continue
                    if line.startswith(":"):
                        continue
                    if line.startswith("event:"):
                        event_name = line[6:].strip()
                    elif line.startswith("data:"):
                        data_lines.append(line[5:].lstrip())
                if data_lines:
                    raw_data = "\n".join(data_lines)
                    try:
                        parsed = json.loads(raw_data)
                    except json.JSONDecodeError:
                        parsed = raw_data
                    yield {"event": event_name, "data": parsed}
        except urllib.error.HTTPError as exc:
            err_body = exc.read().decode("utf-8", "replace")
            exc.close()
            raise FastJudge0Error(exc.code, err_body) from exc

    def execute_batch(
        self,
        submissions: Sequence[Dict[str, Any]],
        wait: bool = True,
        base64_encoded: bool = False,
        stop_on_first_failure: bool = False,
    ) -> List[Dict[str, Any]]:
        qs = urllib.parse.urlencode(
            {
                "base64_encoded": str(base64_encoded).lower(),
                "wait": str(wait).lower(),
            }
        )
        body: Dict[str, Any] = {"submissions": list(submissions)}
        if stop_on_first_failure:
            body["stop_on_first_failure"] = True
        return self._request("POST", f"/submissions/batch?{qs}", payload=body)

    def _poll_batch_until_terminal(
        self,
        initial_rows: List[Dict[str, Any]],
        expected_count: int,
        base64_encoded: bool = False,
        poll_timeout: float = 60.0,
    ) -> List[Dict[str, Any]]:
        is_ready = lambda r: isinstance(r.get("status"), dict) and int(r["status"].get("id") or 0) >= 3
        if len(initial_rows) == expected_count and all(is_ready(r) for r in initial_rows):
            return initial_rows

        tokens = [r.get("token") for r in initial_rows if r.get("token")]
        if len(tokens) != expected_count:
            raise FastJudge0Error(
                502,
                f"Expected {expected_count} submission results/tokens, got {len(initial_rows)}",
            )

        by_tok = {r["token"]: r for r in initial_rows if r.get("token")}
        deadline = time.monotonic() + poll_timeout
        delay = 0.1
        while time.monotonic() < deadline:
            pending = [t for t in tokens if not is_ready(by_tok[t])]
            if not pending:
                break
            q = urllib.parse.urlencode(
                {
                    "tokens": ",".join(pending),
                    "base64_encoded": str(base64_encoded).lower(),
                }
            )
            poll = self._request("GET", f"/submissions/batch?{q}")
            for row in poll.get("submissions", []):
                if isinstance(row, dict) and row.get("token"):
                    by_tok[row["token"]] = row
            if all(is_ready(by_tok[t]) for t in tokens):
                break
            time.sleep(delay)
            delay = min(0.5, delay * 1.5)

        return [by_tok[t] for t in tokens]

    def grade_test_cases(
        self,
        source_code: str,
        language_id: int,
        test_cases: Iterable[TestCase | Dict[str, Any]],
        cpu_time_limit: float = 5.0,
        wall_time_limit: float = 10.0,
        memory_limit: int = 128_000,
        poll_timeout: float = 60.0,
        stop_on_first_failure: bool = False,
    ) -> Dict[str, Any]:
        """Compile once & grade all test cases cleanly (polls receipts if upstream is async)."""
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

        if not payloads:
            return {"passed": 0, "total": 0, "all_passed": False, "results": []}

        raw_results = self.execute_batch(
            payloads, wait=True, stop_on_first_failure=stop_on_first_failure
        )
        results = self._poll_batch_until_terminal(
            raw_results, len(payloads), base64_encoded=False, poll_timeout=poll_timeout
        )
        passed = sum(1 for r in results if (r.get("status") or {}).get("id") == 3)
        return {
            "passed": passed,
            "total": len(payloads),
            "all_passed": len(results) == len(payloads) and passed == len(payloads),
            "results": results,
        }


def _b64(text: str) -> str:
    return base64.b64encode(text.encode("utf-8")).decode("ascii")
