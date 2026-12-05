export declare const NATIVE_LANGUAGES: {
  readonly bash: 46;
  readonly c: 50;
  readonly cpp: 54;
  readonly go: 60;
  readonly java: 62;
  readonly javascript: 63;
  readonly php: 68;
  readonly python: 71;
  readonly rust: 73;
  readonly typescript: 74;
  readonly sql: 82;
  readonly multi_file: 89;
};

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
  compiler_options?: string;
  command_line_arguments?: string;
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

export interface StreamEvent {
  event: string;
  data: unknown;
}

export declare class FastJudge0Client {
  constructor(options?: FastJudge0Options);
  health(): Promise<{ status: string; engine: string }>;
  languages(): Promise<Array<{ id: number; name: string }>>;
  metrics(prometheus?: boolean): Promise<unknown>;
  execute(req: SubmissionRequest, wait?: boolean): Promise<SubmissionResult>;
  executeBatch(
    submissions: SubmissionRequest[],
    wait?: boolean,
    stopOnFirstFailure?: boolean,
  ): Promise<SubmissionResult[]>;
  getSubmission(token: string, base64Encoded?: boolean): Promise<SubmissionResult>;
  deleteSubmission(
    token: string,
    authzToken?: string,
    authzHeader?: string,
  ): Promise<SubmissionResult>;
  stream(req: SubmissionRequest): AsyncGenerator<StreamEvent>;
  gradeTestCases(
    source_code: string,
    language_id: number,
    testCases: TestCase[],
    limits?: Pick<SubmissionRequest, "cpu_time_limit" | "wall_time_limit" | "memory_limit">,
    pollTimeoutMs?: number,
    stopOnFirstFailure?: boolean,
  ): Promise<{
    passed: number;
    total: number;
    allPassed: boolean;
    results: SubmissionResult[];
  }>;
}
