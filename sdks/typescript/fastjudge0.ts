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
} as const;

export interface FastJudge0Options {
  baseUrl?: string;
  token?: string;
  authnHeader?: string;
}

export interface SubmissionRequest {
  language_id: number;
  source_code: string;
  stdin?: string;
  expected_output?: string;
  cpu_time_limit?: number;
  wall_time_limit?: number;
  memory_limit?: number;
  redirect_stderr_to_stdout?: boolean;
}

export interface SubmissionResult {
  token: string;
  language_id: number;
  status: { id: number; description: string };
  stdout: string | null;
  stderr: string | null;
  compile_output: string | null;
  message: string | null;
  time: string | null;
  wall_time: string | null;
  memory: number | null;
  exit_code: number | null;
}

export interface TestCase {
  stdin?: string;
  expected_output?: string;
}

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

  executeBatch(submissions: SubmissionRequest[], wait = true): Promise<SubmissionResult[]> {
    return this.request(`/submissions/batch?base64_encoded=false&wait=${wait}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ submissions }),
    });
  }

  async gradeTestCases(
    source_code: string,
    language_id: number,
    testCases: TestCase[],
    limits?: Pick<SubmissionRequest, "cpu_time_limit" | "wall_time_limit" | "memory_limit">,
  ): Promise<{ passed: number; total: number; allPassed: boolean; results: SubmissionResult[] }> {
    const submissions: SubmissionRequest[] = testCases.map((tc) => ({
      language_id,
      source_code,
      stdin: tc.stdin ?? "",
      ...(tc.expected_output !== undefined ? { expected_output: tc.expected_output } : {}),
      ...limits,
    }));
    const results = await this.executeBatch(submissions, true);
    const passed = results.filter((r) => r.status?.id === 3).length;
    return { passed, total: results.length, allPassed: passed === results.length, results };
  }
}
