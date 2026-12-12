# Contributing

Keep patches small. Include reproduction steps and a regression test for bug
fixes where practical. Explain nonobvious kernel behaviour and ownership
rules. Document safety contracts for unsafe interfaces.

The core runs without an allocator, libc or third-party crates. Keep
distribution-specific code in the integration directory. Avoid unnecessary
abstractions.

Before submitting changes, run:

```sh
cargo fmt --all -- --check
scripts/host-test.sh
python3 scripts/test-tools.py
```

Changes to PID 1 also need a guest test. See [testing](docs/testing.md).
For boot problems, include the architecture, kernel, compiler and relevant
serial output. Remove secrets from logs and service files first.

Do not include a working exploit in a public security report. No separate
security reporting address is currently listed.
