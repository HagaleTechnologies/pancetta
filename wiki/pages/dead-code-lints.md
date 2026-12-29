# What will bite you about the dead-code deny?

PAN-626 put `dead_code = "deny"` and `unused_imports = "deny"` in the root
`Cargo.toml`'s `[workspace.lints.rust]`. Every member except
`pancetta-research` inherits it, so an unused private item or import fails
`cargo check`, clippy and every CI lane. `scripts/ci/test-ci-dead-code-lints.sh`
keeps the table and refuses crate- or module-wide allows. `pancetta-tui` and
the `pancetta` library and binary still carry `#![allow(dead_code,
unused_imports)]` until the follow-up removes them; the guard's `PENDING` list
names them and fails when an entry goes stale.

## A failing crate hides its dependents' errors

Cargo stops at the first crate that fails. Clean bottom-up: `pancetta-ft8` and
`pancetta-config`, then `pancetta-qso` (which takes `pancetta-ft8` as a
dev-dependency), then `pancetta-tui`, then `pancetta`. A run that reports
nothing for a crate above a broken one has not checked it.

## `cargo fix` deletes imports tests still need

A test module's `use super::*` reaches the parent's imports. A non-test build
sees those imports as unused, and `cargo fix` removes them, which breaks the
test build. Move such an import onto its own line under `#[cfg(test)]`
instead.

## Deleting a test-only item deletes tests

An item that only `#[cfg(test)]` code calls is reported as dead in the normal
build. Deleting it means deleting the tests that call it, which changes the
test list. Gate it with `#[cfg(test)]`; for a field or variant only tests read
or build, use `#[cfg_attr(not(test), allow(dead_code))]` with a
`// rationale:` line.

## Platform-only callers need a scoped allow, never `expect`

Some code is called only on one platform: the config directory hardening
(`is_app_data_dir`) and the `config_cli` wizard fixture only under
`cfg(unix)`; in the follow-up crates, the macOS microphone gate
(`mic_access`, `responsibility`), the Unix doctor disk check and the Linux
`/proc/loadavg` reader. A Linux-only check misses an item that is dead on
Windows or macOS, so CI's Windows and macOS lanes are the authority. Use
`#[cfg_attr(not(<callers' cfg>), allow(dead_code))]` with a rationale.
`#[expect(dead_code)]` raises `unfulfilled_lint_expectations` on the platform
that uses the item.

## `--all-targets` skips `required-features` targets

`coord_sim` and `tx_ptt_integration` need `--features test-harness`, so the
workspace check never builds them; `workspace-tx-integration` and the macOS
lane do. `tx_ptt_integration` uses only part of the shared `tests/common`
module, so its `mod common;` carries an item-level allow; `coord_sim` uses all
of it and still reports a helper neither binary uses.

## Things that do not change

`pancetta-research` restates `[workspace.lints.clippy]` in its own `[lints]`
because cargo rejects a `[lints.rust]` beside `workspace = true`; the guard
keeps the copy equal. A git or registry consumer of `pancetta-ft8` (manta)
ignores the lint table; only path dependencies apply it. Doctests are
unaffected: rustdoc wraps them in `#![allow(unused)]`.
