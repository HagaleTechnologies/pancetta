# Contributing to Pancetta

Thank you for your interest in contributing to Pancetta! We welcome contributions from the amateur radio and Rust communities.

## Table of Contents

- [Code of Conduct](#code-of-conduct)
- [Getting Started](#getting-started)
- [Development Setup](#development-setup)
- [Contribution Process](#contribution-process)
- [Coding Standards](#coding-standards)
- [Testing Requirements](#testing-requirements)
- [Documentation](#documentation)
- [Submitting Changes](#submitting-changes)
- [Review Process](#review-process)

## Code of Conduct

### Our Pledge

We pledge to make participation in our project a harassment-free experience for everyone, regardless of:
- Age, body size, disability, ethnicity, gender identity
- Level of experience, nationality, personal appearance
- Race, religion, or sexual identity and orientation

### Expected Behavior

- Use welcoming and inclusive language
- Be respectful of differing viewpoints
- Accept constructive criticism gracefully
- Focus on what's best for the community
- Show empathy towards other community members

### Unacceptable Behavior

- Harassment, trolling, or derogatory comments
- Personal or political attacks
- Public or private harassment
- Publishing others' private information
- Other conduct which could reasonably be considered inappropriate

## Getting Started

### Prerequisites

Before contributing, ensure you have:

1. **Rust via rustup**: Install from [rustup.rs](https://rustup.rs/). The
   repo pins its toolchain in [`rust-toolchain.toml`](rust-toolchain.toml),
   and rustup installs that version on first `cargo` use.
2. **Git**: For version control
3. **GitHub Account**: For submitting PRs

### Fork and Clone

```bash
# Fork the repository on GitHub
# Then clone your fork
git clone https://github.com/YOUR_USERNAME/pancetta.git
cd pancetta

# Add upstream remote
git remote add upstream https://github.com/HagaleTechnologies/pancetta.git

# Verify remotes
git remote -v
```

## Development Setup

### Building the Project

```bash
# Build all packages
cargo build --workspace

# Build in release mode
cargo build --release

# Run tests (`transmit` adds pancetta-ft8's transmitter and the tests still gated on it)
cargo test --workspace --features transmit

# Run with debug logging
RUST_LOG=debug cargo run --bin pancetta
```

### Development Environment

#### VS Code

```json
// .vscode/settings.json
{
  "rust-analyzer.cargo.features": "all",
  "rust-analyzer.checkOnSave.command": "clippy",
  "editor.formatOnSave": true
}
```

#### Vim/Neovim

```vim
" Install rust.vim
Plug 'rust-lang/rust.vim'

" Format on save
let g:rustfmt_autosave = 1
```

## Contribution Process

### 1. Find or Create an Issue

Before starting work:

- Check [existing issues](https://github.com/HagaleTechnologies/pancetta/issues)
- If none exist, create a new issue describing:
  - The problem or feature
  - Your proposed solution
  - Any design considerations

### 2. Create a Feature Branch

```bash
# Update your fork
git checkout main
git pull upstream main
git push origin main

# Create feature branch
git checkout -b feature/your-feature-name
# or
git checkout -b fix/issue-description
```

### 3. Make Your Changes

Follow these guidelines:

- Write clean, idiomatic Rust code
- Add tests for new functionality
- Update documentation as needed
- Keep commits atomic and well-described
- **Respect the clean-room firewall.** Pancetta is MIT/Apache-2.0 and must
  stay free of GPL/copyleft source. Do **not** copy, port, or paraphrase code
  from GPL projects (WSJT-X, JTDX, MSHV, JS8Call, ft8mon, …). Algorithm *ideas*
  from those projects may only enter via a prose-only spec in `research/specs/`
  written by someone who does not then implement it — see
  [`docs/PROVENANCE.md`](docs/PROVENANCE.md). MIT/BSD
  sources (e.g. `ft8_lib`) may be used with attribution at the call site.

### 4. Test Your Changes

```bash
# Run all tests -- the exact command CI's Test workspace step runs
# (pancetta-research is a local-only harness, excluded from CI)
cargo test --workspace --exclude pancetta-research --features transmit

# pancetta-hamlib's mock-rig tests run single-threaded
cargo test -p pancetta-hamlib --lib -- --test-threads=1

cargo check -p pancetta --no-default-features   # local pre-push check (scripts/check.sh); CI dropped the duplicate in PAN-321

# Run one test
cargo test -p <crate> <test_name>

# Check formatting
cargo fmt --all -- --check

# Run the same Clippy command as CI. The workspace denies dead_code and unused_imports (PAN-626).
cargo clippy --workspace --exclude pancetta-research --features transmit

# Or run the local pre-flight: a fast subset of CI plus a compile check of
# pancetta-research, not a full CI mirror (`--fast` skips the test run)
scripts/check.sh
```

### 5. Commit Your Changes

Follow conventional commit format:

```bash
# Format: <type>(<scope>): <subject>

# Examples:
git commit -m "feat(ft8): add deep search algorithm"
git commit -m "fix(audio): resolve buffer overflow"
git commit -m "docs(readme): update installation instructions"
git commit -m "test(dsp): add AGC unit tests"
git commit -m "perf(decoder): optimize LDPC decoding"
```

Types:
- `feat`: New feature
- `fix`: Bug fix
- `docs`: Documentation only
- `style`: Formatting, missing semicolons, etc.
- `refactor`: Code change that neither fixes a bug nor adds a feature
- `perf`: Performance improvement
- `test`: Adding missing tests
- `chore`: Maintenance tasks

## Coding Standards

### Rust Style Guide

Follow the official [Rust Style Guide](https://doc.rust-lang.org/style-guide/) and these additional conventions:

```rust
// Good: Descriptive names
pub struct AudioProcessor {
    sample_rate: u32,
    buffer_size: usize,
}

// Good: Error handling
fn process_audio(data: &[f32]) -> Result<Vec<f32>, AudioError> {
    // Implementation
}

// Good: Documentation
/// Processes audio samples through the DSP pipeline.
///
/// # Arguments
///
/// * `samples` - Input audio samples
/// * `config` - DSP configuration
///
/// # Returns
///
/// Processed audio samples or error
pub fn process_samples(
    samples: &[f32],
    config: &DspConfig,
) -> Result<Vec<f32>, DspError> {
    // Implementation
}
```

### Performance Considerations

For real-time audio code:

```rust
// GOOD: Pre-allocate buffers
let mut buffer = Vec::with_capacity(BUFFER_SIZE);

// BAD: Dynamic allocation in hot path
let buffer = vec![0.0; size]; // Avoid in audio callback

// GOOD: Use iterators
samples.iter()
    .map(|s| s * gain)
    .collect()

// GOOD: Avoid panics in real-time code
if let Some(value) = optional_value {
    // Process
} else {
    // Handle gracefully
}
```

### Documentation Standards

Every public API surface should carry a doc comment that explains the
*why*, not just the *what*. Names already convey what; docs exist to
capture invariants, motivation, and the "gotcha" that a future reader
will trip on.

```rust
/// FT8 decoder.
///
/// Implements the WSJT-X FT8 protocol with optimizations for weak-signal
/// decoding (Costas sync, soft LDPC, OSD second-pass, AP injection).
/// The decoder is bit-exact with `ft8_lib` across the test corpus —
/// behaviour-changing edits must be validated against
/// `pancetta-ft8/tests/ft8lib_crossval_tests.rs` and
/// `pancetta-ft8/tests/wsjtx_compat_tests.rs` before landing.
pub struct Ft8Decoder {
    // ...
}
```

**Per-crate documentation policy.** Each crate's `lib.rs` declares one of:

- `#![deny(missing_docs)]` — every public item must be documented.
  Currently: `pancetta-ft8`, `pancetta-hamlib` and `pancetta-protocol`.
- `#![warn(missing_docs)]` — undocumented items emit warnings; CI
  surfaces them but doesn't fail. Currently: `pancetta-core`.
- `#![allow(missing_docs)] // TODO: documentation pass pending` — opt-in
  policy: contributors are expected to document new items as they land,
  but the existing surface isn't audited yet.

When you add a new public item to a `warn` or `deny` crate, you must
document it. When you add one to an `allow` crate, you should still
document it — the lint is silenced for the existing backlog, not new
work. As coverage grows, please flip the crate from `allow` → `warn`
→ `deny` and remove the TODO comment.

**Dead code and unused imports (PAN-626).** The `[workspace.lints.rust]`
table denies both lints in `cargo check`, Clippy and CI. Delete unused code
and imports. Gate test-only items and imports with `#[cfg(test)]`. For a
field or variant only tests use, apply `#[cfg_attr(not(test), allow(dead_code))]`
with a `// rationale:` comment. For code that must stay, use an item-level
`#[allow(dead_code)]` with a reason. Scope platform exceptions to the
platforms where the code has no caller. Avoid inner lint allowances,
`#[expect(dead_code)]` and workspace-wide `cargo fix --all-targets`. Tests
can use imports through `use super::*`. The local `pancetta-research` crate
keeps its existing lint levels. The `pancetta-tui` library and the `pancetta`
library and binary still allow both lints crate-wide until PAN-676. CI runs `scripts/ci/test-ci-dead-code-lints.sh`
to check the policy.

## Pre-push verification

Run [`scripts/check.sh`](scripts/check.sh) before every `git push`. It runs
the same checks CI runs, in roughly the same order — formatting, clippy,
the workspace tests (including hamlib's separate single-threaded suite),
the examples build, and `cargo deny`. If it passes locally, CI will pass
remotely.

```bash
scripts/check.sh            # full sweep, ~5–10 min
scripts/check.sh --fast     # skip the full test lane (~30 sec)
scripts/check.sh --fix      # auto-correct what fmt + clippy can fix
```

Recommended one-time setup:

```bash
# Get cargo-deny (the version CI pins) so the supply-chain lane runs locally.
# The advisory comparison also needs jq.
cargo install --locked --version 0.22.2 cargo-deny

# The lane compares advisories with your local origin/main; refresh it first:
git fetch origin main

# The absolute advisory scan main's push and schedule runs make:
scripts/ci/deny-advisories.sh --absolute

# Hook the script into git so you can't push without running it:
ln -s ../../scripts/check.sh .git/hooks/pre-push
```

The supply-chain lane mirrors CI's Cargo Deny job (PAN-639): `cargo deny
check bans licenses sources` is absolute, and
`scripts/ci/deny-advisories.sh --base <origin/main>` fails only on an
advisory id or yanked crate version that `origin/main` does not also report.
An advisory already on main is logged as `already on main` and does not
block the push. The hook never fetches; without a local `origin/main` it
stops and asks you to run `git fetch origin main`.

The CI workflow file (`.github/workflows/ci.yml`) is the source of truth
for what gets gated. If you add a new check there, mirror it into
`scripts/check.sh` so the local pre-flight stays honest.

### Tests must not assume host capabilities

CI runs on headless Linux containers — no audio devices, no serial
ports, no rig. A test that asserts host-level resources exist (audio
input device, a specific TTY, a network endpoint, the system clock
within tolerance) will pass on your dev machine and break CI. Two
kinds of tests, two policies:

- **Capability-independent tests.** The vast majority. Code under
  test is exercised with synthesized inputs. These run in every
  `cargo test` invocation.
- **Hardware/network-dependent tests.** These need a real device or
  a live endpoint. Mark with `#[ignore]` and a comment explaining
  what the operator must arrange:

  ```rust
  #[test]
  #[ignore = "requires real cpal input device — run with --ignored on dev box"]
  fn live_audio_capture_smoke() { … }
  ```

  Run them locally with `cargo test -- --ignored` when you have the
  hardware available. They never block CI.

When testing enumeration logic, assert on the **shape** of the result
(returned `Ok`, the iterator yields without panicking) — never on
*how many* items came back. `device::tests::test_enumerate_audio_devices`
is the canonical example.

## Testing Requirements

### Unit Tests

Unit tests go in the same crate, `src/<module>/tests/`: one file per behaviour,
declared from the module under test so the tests keep access to private items.

```rust
// pancetta-qso/src/qso_manager.rs
#[cfg(test)]
#[path = "qso_manager/tests/clock_step_watchdog_tests.rs"]
mod clock_step_watchdog_tests;
```

```rust
// pancetta-qso/src/qso_manager/tests/clock_step_watchdog_tests.rs
// PAN-296. Formerly the inline module `pan296_watchdog_tests`.
use super::*;

#[tokio::test]
async fn three_qsos_survive_forward_step_then_expire_from_recovery() {
    // ...
}
```

- The `#[path]` string is relative to the directory that holds the declaring
  file. From `qso_manager.rs` it is `"qso_manager/tests/<name>.rs"`. From a
  `mod.rs` file, such as `station_agent/mod.rs`, it is `"tests/<name>.rs"`.
- The test module is still a child of the module under test. `use super::*;`
  reaches private items, and sibling test modules share helpers through
  `super::<sibling>::`.
- Name the module and its file after the behaviour under test, ending in
  `_tests`, not after the ticket that added it. Name the ticket in a comment on
  the first line of the file.
- A test's full name is `<module path>::<test module>::<test>`, so renaming a
  test module renames every test in it. Update scripts, `docs/` and `wiki/` that
  name the module in the same PR.
- `include_str!` and other file-relative macros resolve from the test file.
- Test-only items that production code uses, such as a probe, a
  `#[cfg(test)]` constructor or a `#[cfg(test)]` field, stay next to that code.
- A file whose tests are one short `mod tests` block may keep it inline. Move it
  to `src/<module>/tests/` when the file gains a second test module or the block
  grows past a few hundred lines.

### Integration Tests

Place integration tests in `tests/` directory:

```rust
// tests/integration_test.rs
use pancetta_lib::*;

#[test]
fn test_full_pipeline() {
    // Test complete audio -> DSP -> FT8 pipeline
}
```

### Performance Tests

```rust
// benches/performance.rs
use criterion::{black_box, criterion_group, criterion_main, Criterion};

fn bench_ft8_decode(c: &mut Criterion) {
    c.bench_function("ft8_decode", |b| {
        b.iter(|| decode_ft8(black_box(&samples)))
    });
}
```

#### Decoder cost gate (PAN-582)

A decoder change in `pancetta-ft8` should pass
`python3 scripts/opt_gate.py run` on the fixture recordings (and on an
off-air directory when one is at hand, via `--corpus`): it fails when the
unlimited-budget decode sets lose a decode or shift a shared decode's
SNR/frequency, and reports the CPU, wall and instruction cost per window
alongside. It is local-only and never runs in CI; see
`pancetta-ft8/README.md` § Profiling for the flags.

#### Live-air recall against jt9 (PAN-533)

To see how much of what jt9 hears the shipped pipeline recovers on real
off-air audio, run
`python3 scripts/live_recall.py run --manifest research/corpus/live-air/<set>.manifest.json`.
It decodes the set's windows with the shipped FT8 config (preset `deep`
by default), scores them against the manifest's `jt9 -8 -d 3` truth, and
prints recall plus each miss's stage: merge, time budget, decode or
candidate search. `list` shows a set and its truth; `truth` imports jt9
truth on a host that has the recordings. The Python tests run with
`python3 -I -m unittest discover -s scripts/tests -p 'test_live_recall.py'`.
It is local-only and never runs in CI. The manifest format is in
`research/README.md` § Live-air sets, the metrics in
`docs/decoder-comparison.md`.

## Documentation

### Code Comments

```rust
// Good: Explain WHY, not WHAT
// We use a ring buffer here to avoid allocations
// in the real-time audio callback
let buffer = RingBuffer::new(1024);

// Bad: Redundant comment
// Create a new buffer with size 1024
let buffer = Buffer::new(1024);
```

### README Updates

Update README.md when:
- Adding new features
- Changing installation steps
- Modifying configuration options
- Updating performance metrics

### API Documentation

```bash
# Generate and view docs
cargo doc --open

# Generate docs with private items
cargo doc --document-private-items
```

## Submitting Changes

### Pull Request Template

GitHub pre-fills
[`.github/PULL_REQUEST_TEMPLATE.md`](.github/PULL_REQUEST_TEMPLATE.md);
fill in every section.

### Before Submitting

1. **Update from upstream**:
   ```bash
   git fetch upstream
   git rebase upstream/main
   ```

2. **Run full test suite**:
   ```bash
   scripts/check.sh
   ```

3. **Squash commits if needed**:
   ```bash
   git rebase -i HEAD~n
   ```

4. **Push to your fork**:
   ```bash
   git push origin feature/your-feature
   ```

5. **Create Pull Request** on GitHub

## Review Process

### What to Expect

1. **Automated Checks**: CI will run tests, formatting, and linting
2. **Code Review**: CI and an automated Codex review run on every PR ([convergence policy](docs/DECISIONS/2026-08-07-pr-review-convergence-policy.md)). The maintainer reviews and merges; there is no guaranteed turnaround.
3. **Feedback**: Address any requested changes
4. **Merge**: PRs are reviewed and merged by the maintainer. CI (fmt, clippy, full test suite, cargo-deny) must be green.

### Review Criteria

- **Correctness**: Does it work as intended?
- **Performance**: No regressions in critical paths
- **Style**: Follows project conventions
- **Testing**: Adequate test coverage
- **Documentation**: Clear and complete

### After Merge

```bash
# Update your local main
git checkout main
git pull upstream main

# Delete feature branch
git branch -d feature/your-feature
git push origin --delete feature/your-feature
```

## Getting Help

### Resources

- **Documentation**: [docs/](./docs/)
- **Issues**: [GitHub Issues](https://github.com/HagaleTechnologies/pancetta/issues) (bugs and features)

### Maintainers

Maintained by Hagale Technologies (W5AU).

## Recognition

Contributors are recognized in:
- Release notes
- Project documentation

## License

By contributing, you agree that your contributions will be dual-licensed under MIT OR Apache-2.0, the same terms as the project (see README §License).

---

**Thank you for contributing to Pancetta! Your efforts help advance amateur radio technology.**

73 de Pancetta Team 📻