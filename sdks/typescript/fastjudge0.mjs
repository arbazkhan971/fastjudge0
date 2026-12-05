export const NATIVE_LANGUAGES = Object.freeze({
  bash: 46,
  c: 50,
  cpp: 54,
  go: 60,
  java: 62,
  javascript: 63,
  php: 68,
  python: 71,
  rust: 73,
  typescript: 74,
  sql: 82,
  multi_file: 89,
});

const isTerminal = (r) => typeof r?.status?.id === "number" && r.status.id >= 3;
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

export class FastJudge0Client {
  constructor(options = {}) {
    this.baseUrl = (options.baseUrl ?? "http://localhost:2358").replace(/\/+$/, "");
    this.token = options.token;
    this.authnHeader = options.authnHeader ?? "X-Auth-Token";
  }

  _headers(extra) {
    const out = { Accept: "application/json", ...extra };
    if (this.token) {
      out[this.authnHeader] = this.token;
    }
    return out;
  }

  async _request(path, init = {}) {
    const res = await fetch(`${this.baseUrl}${path}`, {
      ...init,
      headers: this._headers(init.headers),
    });
    const text = await res.text();
    if (!res.ok) {
      throw new Error(`FastJudge0 HTTP ${res.status}: ${text}`);
    }
    const ctype = res.headers.get("content-type") ?? "";
    if (ctype.includes("application/json") || text.startsWith("{") || text.startsWith("[")) {
      return JSON.parse(text);
    }
    return text;
  }

  health() {
    return this._request("/healthz");
  }

  languages() {
    return this._request("/languages");
  }

  metrics(prometheus = false) {
    if (prometheus) {
      return this._request("/metrics/prometheus", { headers: { Accept: "text/plain" } });
    }
    return this._request("/metrics");
  }

  execute(req, wait = true) {
    return this._request(`/submissions?base64_encoded=false&wait=${wait}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(req),
    });
  }

  executeBatch(submissions, wait = true, stopOnFirstFailure = false) {
    return this._request(`/submissions/batch?base64_encoded=false&wait=${wait}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        submissions,
        ...(stopOnFirstFailure ? { stop_on_first_failure: true } : {}),
      }),
    });
  }

  async gradeTestCases(
    source_code,
    language_id,
    testCases,
    limits = {},
    pollTimeoutMs = 60_000,
    stopOnFirstFailure = false,
  ) {
    if (!Array.isArray(testCases) || testCases.length === 0) {
      return { passed: 0, total: 0, allPassed: false, results: [] };
    }
    const submissions = testCases.map((tc) => ({
      language_id,
      source_code,
      stdin: tc.stdin ?? "",
      ...(tc.expected_output !== undefined ? { expected_output: tc.expected_output } : {}),
      ...limits,
    }));
    const raw = await this.executeBatch(submissions, true, stopOnFirstFailure);
    let results = raw;

    if (raw.length !== submissions.length || !raw.every(isTerminal)) {
      const tokens = raw.map((r) => r.token).filter(Boolean);
      if (tokens.length !== submissions.length) {
        throw new Error(`Expected ${submissions.length} results/tokens, got ${raw.length}`);
      }
      const byTok = new Map();
      for (const r of raw) {
        if (r.token) byTok.set(r.token, r);
      }
      const deadline = Date.now() + pollTimeoutMs;
      let delay = 100;
      while (Date.now() < deadline) {
        const pending = tokens.filter((t) => !isTerminal(byTok.get(t)));
        if (pending.length === 0) break;
        const poll = await this._request(
          `/submissions/batch?tokens=${encodeURIComponent(pending.join(","))}&base64_encoded=false`,
        );
        for (const row of poll.submissions ?? []) {
          if (row?.token) byTok.set(row.token, row);
        }
        if (tokens.every((t) => isTerminal(byTok.get(t)))) break;
        await sleep(delay);
        delay = Math.min(500, Math.round(delay * 1.5));
      }
      results = tokens.map((t) => byTok.get(t));
    }

    const passed = results.filter((r) => r?.status?.id === 3).length;
    return {
      passed,
      total: submissions.length,
      allPassed: results.length === submissions.length && passed === submissions.length,
      results,
    };
  }
}
