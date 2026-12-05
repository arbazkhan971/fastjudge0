import test from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { FastJudge0Client, NATIVE_LANGUAGES } from "./fastjudge0.mjs";

function startMockServer() {
  const requests = [];
  let batchPollCount = 0;

  const server = http.createServer(async (req, res) => {
    const chunks = [];
    for await (const c of req) chunks.push(c);
    const raw = Buffer.concat(chunks).toString("utf8");
    const body = raw ? JSON.parse(raw) : null;
    requests.push({ method: req.method, url: req.url, headers: req.headers, body });

    const json = (code, obj) => {
      res.writeHead(code, { "Content-Type": "application/json" });
      res.end(JSON.stringify(obj));
    };

    if (req.method === "GET" && req.url === "/healthz") {
      return json(200, { status: "ok", engine: "fastjudge0-rust" });
    }
    if (req.method === "GET" && req.url?.startsWith("/submissions/tok-get?")) {
      return json(200, { token: "tok-get", status: { id: 3, description: "Accepted" }, stdout: "ok\n" });
    }
    if (req.method === "DELETE" && req.url === "/submissions/tok-get") {
      return json(200, { token: "tok-get", status: { id: 3, description: "Accepted" } });
    }
    if (req.method === "POST" && req.url?.startsWith("/submissions/stream?")) {
      res.writeHead(200, { "Content-Type": "text/event-stream" });
      res.write('event: status\ndata: {"token":"s-1","status":{"id":2,"description":"Processing"}}\n\n');
      res.write('event: result\ndata: {"token":"s-1","status":{"id":3,"description":"Accepted"},"stdout":"stream-ok\\n"}\n\n');
      return res.end();
    }
    if (req.method === "GET" && req.url?.startsWith("/submissions/batch?")) {
      batchPollCount += 1;
      return json(200, {
        submissions: [
          { token: "t1", status: { id: 3, description: "Accepted" } },
          { token: "t2", status: { id: 3, description: "Accepted" } },
        ],
      });
    }
    if (req.method === "POST" && req.url?.startsWith("/submissions/batch?")) {
      const subs = body?.submissions ?? [];
      if (subs.some((s) => s.stdin === "poll")) {
        return json(201, [
          { token: "t1", status: { id: 1, description: "In Queue" } },
          { token: "t2", status: { id: 2, description: "Processing" } },
        ]);
      }
      return json(
        200,
        subs.map((_, idx) => ({ token: `t-${idx}`, status: { id: 3, description: "Accepted" } })),
      );
    }
    if (req.method === "POST" && req.url?.startsWith("/submissions?")) {
      if (body?.callback_url === "http://127.0.0.1:9999/cb") {
        return json(422, { error: "loopback blocked" });
      }
      return json(200, { token: "tok-1", status: { id: 3, description: "Accepted" }, stdout: "ok\n" });
    }
    return json(404, { error: "not found" });
  });

  return new Promise((resolve) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolve({
        server,
        requests,
        getBatchPollCount: () => batchPollCount,
        baseUrl: `http://127.0.0.1:${addr.port}`,
      });
    });
  });
}

test("FastJudge0Client covers v0.6.0 API surface", async () => {
  assert.equal(Object.keys(NATIVE_LANGUAGES).length, 12);
  assert.equal(NATIVE_LANGUAGES.multi_file, 89);

  const mock = await startMockServer();
  try {
    const client = new FastJudge0Client({ baseUrl: mock.baseUrl, token: "sec-tok" });
    const h = await client.health();
    assert.equal(h.status, "ok");

    const single = await client.execute({
      language_id: NATIVE_LANGUAGES.multi_file,
      files: [{ path: "run", content: "#!/bin/sh\necho ok\n" }],
    });
    assert.equal(single.token, "tok-1");

    await assert.rejects(
      () =>
        client.execute({
          language_id: NATIVE_LANGUAGES.python,
          source_code: "print(1)",
          callback_url: "http://127.0.0.1:9999/cb",
        }),
      /FastJudge0 HTTP 422/,
    );

    const fetched = await client.getSubmission("tok-get");
    assert.equal(fetched.stdout, "ok\n");

    const deleted = await client.deleteSubmission("tok-get", "adm-tok");
    assert.equal(deleted.token, "tok-get");
    const delReq = mock.requests.find((r) => r.method === "DELETE");
    assert.equal(delReq?.headers["x-auth-user"], "adm-tok");
    assert.equal(delReq?.headers["x-auth-token"], "sec-tok");

    const graded = await client.gradeTestCases(
      "print(1)",
      NATIVE_LANGUAGES.python,
      [{ stdin: "poll" }, { stdin: "ok" }],
      {},
      5000,
      true,
    );
    assert.equal(graded.allPassed, true);
    assert.equal(graded.passed, 2);
    assert.equal(mock.getBatchPollCount(), 1);

    const events = [];
    for await (const ev of client.stream({
      language_id: NATIVE_LANGUAGES.python,
      source_code: "print('stream-ok')",
    })) {
      events.push(ev);
    }
    assert.equal(events.length, 2);
    assert.equal(events[0].event, "status");
    assert.equal(events[1].event, "result");
    assert.equal(events[1].data.stdout, "stream-ok\n");
  } finally {
    await new Promise((resolve) => mock.server.close(resolve));
  }
});
