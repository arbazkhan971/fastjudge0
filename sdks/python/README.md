# fastjudge0 (Python SDK)

Zero-dependency stdlib-only Python client for [FastJudge0](https://github.com/arbazkhan971/fastjudge0) and Judge0 APIs (`v0.6.0`).

## Installation

Install directly from GitHub Release wheels:

```bash
pip install "https://github.com/arbazkhan971/fastjudge0/releases/download/v0.6.0/fastjudge0-0.6.0-py3-none-any.whl"
```

Or from Git / PyPI (when published):

```bash
pip install "git+https://github.com/arbazkhan971/fastjudge0.git@v0.6.0#subdirectory=sdks/python"
# or: pip install fastjudge0
```

## Quickstart (`grade_test_cases`)

```python
from fastjudge0 import FastJudge0Client, NATIVE_LANGUAGES

client = FastJudge0Client("http://localhost:2358")
summary = client.grade_test_cases(
    source_code="a, b = map(int, input().split()); print(a + b)",
    language_id=NATIVE_LANGUAGES["python"],
    test_cases=[
        {"stdin": "2 3\n", "expected_output": "5\n"},
        {"stdin": "10 20\n", "expected_output": "30\n"},
    ],
)
print(summary["passed"], "/", summary["total"])
```

## Multi-File Projects (`files[]` + ID `89`) & Real-Time SSE Streaming

```python
# Inline multi-file project
res = client.execute(
    language_id=NATIVE_LANGUAGES["multi_file"],
    files=[
        {"path": "compile", "content": "#!/usr/bin/env bash\ngcc main.c -O2 -o run\n"},
        {"path": "main.c", "content": "#include <stdio.h>\nint main(){ puts(\"ok\"); }\n"},
    ],
)

# Real-time SSE events (`status`, `result`)
for ev in client.stream("print('streamed')", language_id=NATIVE_LANGUAGES["python"]):
    print(ev["event"], ev["data"])
```
