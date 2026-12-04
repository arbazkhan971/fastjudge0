# fastjudge0 (Python SDK)

Zero-dependency Python client for [FastJudge0](https://github.com/arbazkhan971/fastjudge0) and Judge0 APIs.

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
