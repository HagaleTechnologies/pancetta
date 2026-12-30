# What will bite you about the dead-code deny?

Cargo stops at a failed dependency, so resolve diagnostics in dependency
order. Put imports that only tests need under `#[cfg(test)]`. Automatic
`cargo fix` can remove imports that tests get through `use super::*`.
Keep test-only helpers under `#[cfg(test)]` so their tests still run.

Check each supported platform. The microphone gate and responsibility
relaunch run on macOS. The disk check and config directory hardening run
on Unix. The `/proc/loadavg` reader runs on Linux. Scope an item allowance
to builds with no caller and record why. An `#[expect(dead_code)]` would
report an unfulfilled expectation on the platform that calls the item.

`cargo check --all-targets` skips targets whose required features are off.
Check `coord_sim` and `tx_ptt_integration` with `--features test-harness`.
The latter uses a subset of their shared `tests/common` module.

Cargo does not support a partial override of inherited lints. Research
copies the workspace's Clippy table to keep Rust lint defaults, and CI
checks that the copy matches. Cargo caps lints for Git and registry
dependencies. A path dependency can enforce the deny. Rustdoc permits
unused code in doctest wrappers.

Three crate roots still allow both lints: the `pancetta-tui` library and
the `pancetta` library and binary. The CI guard lists them in `PENDING` and
fails when an entry goes stale. PAN-676 removes them.
