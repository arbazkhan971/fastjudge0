## Summary
<!-- Describe what this PR changes and why -->

## Verification Checklist
- [ ] `cargo fmt --check` passes
- [ ] `cargo test` passes
- [ ] `cargo clippy --all-targets -- -D warnings` passes
- [ ] If touching execution or Judge0 wire behavior, `benchmarks/parity_test.py` passes against `judge0/judge0:1.13.1`
