# Contributing to FastJudge0

Thanks for helping make `fastjudge0` faster, safer, and compatible across more languages!

## Development Setup

1. Run unit tests and lints locally (works on macOS or Linux):

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

2. Full container integration & parity tests require a Linux host with cgroup v1 (`systemd.unified_cgroup_hierarchy=0`) and Docker:

```bash
docker compose up -d --build
python3 benchmarks/parity_test.py --stock http://127.0.0.1:2358 --fast http://127.0.0.1:2359
```

## Adding a Native Language

1. Add the language ID and compiler/runtime command in [`src/languages.rs`](src/languages.rs).
2. Add single-case and (optional) multi-case batch harness support in [`src/runner.rs`](src/runner.rs) and `harness/`.
3. Add parity test cases in [`benchmarks/parity_test.py`](benchmarks/parity_test.py) verifying `Accepted`, `Wrong Answer`, `Compilation Error` (if compiled), `TLE`, and runtime error behavior match Stock Judge0 `1.13.1`.
4. Ensure `cargo test` and `cargo clippy --all-targets -- -D warnings` pass cleanly before opening a PR.
