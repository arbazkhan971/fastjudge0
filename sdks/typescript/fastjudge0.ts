export const NATIVE_LANGUAGES = {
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
} as const;

export interface FastJudge0Options {
  baseUrl?: string;
  token?: string;
  authnHeader?: string;
}

export interface InlineFile {
  path: string;
  content: string;
}

export interface SubmissionRequest {
  language_id: number;
  source_code?: string;
  stdin?: string;
  expected_output?: string;
  cpu_time_limit?: number;
  wall_time_limit?: number;
  memory_limit?: number;
  redirect_stderr_to_stdout?: boolean;
  additional_files?: string;
  files?: InlineFile[];
  callback_url?: string;
}

export interface SubmissionResult {
  token: string;
  language_id?: number;
  status: { id: number; description: string };
  stdout: string | null;
  stderr: string | null;
  compile_output: string | null;
  message: string | null;
  time: string | null;
  wall_time: string | null;
  memory: number | null;
  exit_code: number | null;
  exit_signal?: number | null;
}

export interface TestCase {
  stdin?: string;
  expected_output?: string;
}

const isTerminal = (r: Partial<SubmissionResult> | undefined): boolean =>
  typeof r?.status?.id === "number" && r.status.id >= 3;

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

export class FastJudge0Client {
  private readonly baseUrl: string;
  private readonly token?: string;
  private readonly authnHeader: string;

  constructor(options: FastJudge0Options = {}) {
    this.baseUrl = (options.baseUrl ?? "http://localhost:2358").replace(/\/+$/, "");
    this.token = options.token;
    this.authnHeader = options.authnHeader ?? "X-Auth-Token";
  }

  private headers(extra?: Record<string, string>): Record<string, string> {
    const out: Record<string, string> = { Accept: "application/json", ...extra };
    if (this.token) {
      out[this.authnHeader] = this.token;
    }
    return out;
  }

  private async request<T>(path: string, init?: RequestInit): Promise<T> {
    const res = await fetch(`${this.baseUrl}${path}`, {
      ...init,
      headers: this.headers(init?.headers as Record<string, string> | undefined),
    });
    const text = await res.text();
    if (!res.ok) {
      throw new Error(`FastJudge0 HTTP ${res.status}: ${text}`);
    }
    const ctype = res.headers.get("content-type") ?? "";
    if (ctype.includes("application/json") || text.startsWith("{") || text.startsWith("[")) {
      return JSON.parse(text) as T;
    }
    return text as unknown as T;
  }

  health(): Promise<{ status: string; engine: string }> {
    return this.request("/healthz");
  }

  languages(): Promise<Array<{ id: number; name: string }>> {
    return this.request("/languages");
  }

  metrics(prometheus = false): Promise<unknown> {
    if (prometheus) {
      return this.request("/metrics/prometheus", { headers: { Accept: "text/plain" } });
    }
    return this.request("/metrics");
  }

  execute(req: SubmissionRequest, wait = true): Promise<SubmissionResult> {
    return this.request(`/submissions?base64_encoded=false&wait=${wait}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(req),
    });
  }

  executeBatch(
    submissions: SubmissionRequest[],
    wait = true,
    stopOnFirstFailure = false,
  ): Promise<SubmissionResult[]> {
    return this.request(`/submissions/batch?base64_encoded=false&wait=${wait}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        submissions,
        ...(stopOnFirstFailure ? { stop_on_first_failure: true } : {}),
      }),
    });
  }

  async gradeTestCases(
    source_code: string,
    language_id: number,
    testCases: TestCase[],
    limits?: Pick<SubmissionRequest, "cpu_time_limit" | "wall_time_limit" | "memory_limit">,
    pollTimeoutMs = 60_000,
    stopOnFirstFailure = false,
  ): Promise<{ passed: number; total: number; allPassed: boolean; results: SubmissionResult[] }> {
    if (testCases.length === 0) {
      return { passed: 0, total: 0, allPassed: false, results: [] };
    }
    const submissions: SubmissionRequest[] = testCases.map((tc) => ({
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
      const byTok = new Map<string, SubmissionResult>();
      for (const r of raw) {
        if (r.token) byTok.set(r.token, r);
      }
      const deadline = Date.now() + pollTimeoutMs;
      let delay = 100;
      while (Date.now() < deadline) {
        const pending = tokens.filter((t) => !isTerminal(byTok.get(t)));
        if (pending.length === 0) break;
        const poll = await this.request<{ submissions: SubmissionResult[] }>(
          `/submissions/batch?tokens=${encodeURIComponent(pending.join(","))}&base64_encoded=false`,
        );
        for (const row of poll.submissions ?? []) {
          if (row?.token) byTok.set(row.token, row);
        }
        if (tokens.every((t) => isTerminal(byTok.get(t)))) break;
        await sleep(delay);
        delay = Math.min(500, Math.round(delay * 1.5));
      }
      results = tokens.map((t) => byTok.get(t)!);
    }

    const passed = results.filter((r) => r.status?.id === 3).length;
    return {
      passed,
      total: submissions.length,
      allPassed: results.length === submissions.length && passed === submissions.length,
      results,
    };
  }
}
