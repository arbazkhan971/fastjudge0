# fastjudge0 (Node 18+ ESM & TypeScript SDK)

Zero-dependency client using standard `fetch` (Node 18+, Bun, Deno, Cloudflare Workers) for [FastJudge0](https://github.com/arbazkhan971/fastjudge0) and Judge0 APIs (`v0.6.0`).

## Installation

From GitHub Release tarball:

```bash
npm install "https://github.com/arbazkhan971/fastjudge0/releases/download/v0.6.0/fastjudge0-0.6.0.tgz"
```

From GitHub Packages (`https://npm.pkg.github.com`):

```bash
npm install @arbazkhan971/fastjudge0 --registry=https://npm.pkg.github.com
```

## Quickstart

```js
import { FastJudge0Client, NATIVE_LANGUAGES } from "fastjudge0";

const client = new FastJudge0Client({ baseUrl: "http://localhost:2358" });
const summary = await client.gradeTestCases(
  "a, b = map(int, input().split()); print(a + b)",
  NATIVE_LANGUAGES.python,
  [{ stdin: "2 3\n", expected_output: "5\n" }],
);
console.log(summary);
```

## Multi-File (`files[]` + ID `89`) & Real-Time SSE Streaming

```js
const multi = await client.execute({
  language_id: NATIVE_LANGUAGES.multi_file,
  files: [
    { path: "run", content: "#!/usr/bin/env bash\necho ok\n" },
  ],
});

for await (const ev of client.stream({
  language_id: NATIVE_LANGUAGES.python,
  source_code: "print('streamed')",
})) {
  console.log(ev.event, ev.data);
}
```
