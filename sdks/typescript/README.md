# fastjudge0 (Node 18+ ESM & TypeScript SDK)

Zero-dependency client using standard `fetch` (Node 18+, Bun, Deno, Cloudflare Workers).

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
