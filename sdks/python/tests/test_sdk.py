import http.server
import json
import threading
import unittest
from typing import Any, Dict, List

from fastjudge0 import (
    NATIVE_LANGUAGES,
    FastJudge0Client,
    FastJudge0Error,
    TestCase,
    __version__,
)


class _State:
    def __init__(self) -> None:
        self.requests: List[Dict[str, Any]] = []
        self.batch_polls = 0


def _make_handler(state: _State):
    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: Any) -> None:  # noqa: A002
            return

        def _read_json(self) -> Any:
            length = int(self.headers.get("Content-Length", "0"))
            raw = self.rfile.read(length) if length else b""
            return json.loads(raw.decode("utf-8")) if raw else None

        def _send_json(self, code: int, payload: Any) -> None:
            body = json.dumps(payload).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self) -> None:  # noqa: N802
            state.requests.append({"method": "GET", "path": self.path, "headers": dict(self.headers)})
            if self.path.startswith("/submissions/batch?"):
                state.batch_polls += 1
                self._send_json(
                    200,
                    {
                        "submissions": [
                            {"token": "tok-1", "status": {"id": 3, "description": "Accepted"}, "stdout": "5\n"},
                            {"token": "tok-2", "status": {"id": 3, "description": "Accepted"}, "stdout": "30\n"},
                        ]
                    },
                )
                return
            if self.path.startswith("/submissions/tok-99?"):
                self._send_json(200, {"token": "tok-99", "status": {"id": 3, "description": "Accepted"}, "stdout": "hi\n"})
                return
            if self.path == "/healthz":
                self._send_json(200, {"status": "ok", "engine": "fastjudge0-rust"})
                return
            self._send_json(404, {"error": "not found"})

        def do_POST(self) -> None:  # noqa: N802
            body = self._read_json()
            state.requests.append({"method": "POST", "path": self.path, "headers": dict(self.headers), "body": body})
            if self.path == "/submissions?base64_encoded=false&wait=true" and body.get("callback_url") == "http://169.254.169.254/latest":
                self._send_json(422, {"error": "private callback blocked"})
                return
            if self.path.startswith("/submissions/stream?"):
                payload = (
                    'event: status\ndata: {"token":"tok-sse","status":{"id":2,"description":"Processing"}}\n\n'
                    'event: result\ndata: {"token":"tok-sse","status":{"id":3,"description":"Accepted"},"stdout":"ok\\n"}\n\n'
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
                return
            if self.path.startswith("/submissions/batch?"):
                subs = body.get("submissions", [])
                if any(s.get("stdin") == "async" for s in subs):
                    self._send_json(
                        201,
                        [
                            {"token": "tok-1", "status": {"id": 1, "description": "In Queue"}},
                            {"token": "tok-2", "status": {"id": 2, "description": "Processing"}},
                        ],
                    )
                else:
                    self._send_json(
                        200,
                        [{"token": f"t-{i}", "status": {"id": 3, "description": "Accepted"}} for i, _ in enumerate(subs)],
                    )
                return
            if self.path.startswith("/submissions?"):
                self._send_json(200, {"token": "tok-single", "status": {"id": 3, "description": "Accepted"}, "stdout": "ok\n"})
                return
            self._send_json(404, {"error": "unknown"})

        def do_DELETE(self) -> None:  # noqa: N802
            state.requests.append({"method": "DELETE", "path": self.path, "headers": dict(self.headers)})
            self._send_json(200, {"token": "tok-99", "status": {"id": 3, "description": "Accepted"}})

    return Handler


class PythonSdkTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.state = _State()
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _make_handler(self.state))
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        host, port = self.server.server_address
        self.client = FastJudge0Client(f"http://{host}:{port}", token="sec-1")

    def tearDown(self) -> None:
        self.server.shutdown()
        self.server.server_close()

    def test_languages_and_version(self) -> None:
        self.assertEqual(__version__, "0.6.0")
        self.assertEqual(len(NATIVE_LANGUAGES), 12)
        self.assertEqual(NATIVE_LANGUAGES["multi_file"], 89)

    def test_execute_multifile_and_error(self) -> None:
        res = self.client.execute(
            language_id=NATIVE_LANGUAGES["multi_file"],
            files=[{"path": "run", "content": "#!/bin/sh\necho ok\n"}],
            additional_files="UEsFBgAAAAAAAAAAAAAAAAAAAAAAAA==",
            compiler_options="-O2",
            command_line_arguments="arg1",
        )
        self.assertEqual(res["token"], "tok-single")
        post = self.state.requests[-1]
        self.assertEqual(post["headers"].get("X-Auth-Token"), "sec-1")
        self.assertEqual(post["body"]["files"][0]["path"], "run")
        self.assertEqual(post["body"]["additional_files"], "UEsFBgAAAAAAAAAAAAAAAAAAAAAAAA==")

        with self.assertRaises(FastJudge0Error) as ctx:
            self.client.execute(
                source_code="print(1)",
                language_id=NATIVE_LANGUAGES["python"],
                callback_url="http://169.254.169.254/latest",
            )
        self.assertEqual(ctx.exception.status, 422)

    def test_get_delete_and_batch_polling(self) -> None:
        fetched = self.client.get_submission("tok-99")
        self.assertEqual(fetched["stdout"], "hi\n")

        deleted = self.client.delete_submission("tok-99", authz_token="adm-9")
        self.assertEqual(deleted["token"], "tok-99")
        del_req = self.state.requests[-1]
        self.assertEqual(del_req["method"], "DELETE")
        self.assertEqual(del_req["headers"].get("X-Auth-User"), "adm-9")

        summary = self.client.grade_test_cases(
            "print(1)",
            NATIVE_LANGUAGES["python"],
            [TestCase(stdin="async", expected_output="5\n"), {"stdin": "b", "expected_output": "30\n"}],
            stop_on_first_failure=True,
        )
        self.assertTrue(summary["all_passed"])
        self.assertEqual(summary["passed"], 2)
        self.assertEqual(self.state.batch_polls, 1)

    def test_sse_stream(self) -> None:
        events = list(
            self.client.stream(
                source_code="print('ok')",
                language_id=NATIVE_LANGUAGES["python"],
                files=[{"path": "helper.py", "content": "X = 1\n"}],
            )
        )
        self.assertEqual(len(events), 2)
        self.assertEqual(events[0]["event"], "status")
        self.assertEqual(events[1]["event"], "result")
        self.assertEqual(events[1]["data"]["stdout"], "ok\n")


if __name__ == "__main__":
    unittest.main()
