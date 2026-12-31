#!/usr/bin/env bash
# scripts/check.sh — local pre-push verification.
#
# GATE MODEL (2026-06-28): GitHub CI (.github/workflows/ci.yml) is the
# AUTHORITATIVE gate. Its heavy lanes (full workspace tests, examples build,
# cargo-deny, cross-platform) run on every PR *and* every push to main —
# except a push whose commit a merge-group CI run already verified at both
# heavy lanes, which skips them (PAN-367: the merge queue fast-forwards main
# onto the already-tested tree; a cache-key-input change still runs them; see
# docs/DECISIONS/config-and-platform.md). `main` is therefore comprehensively
# gated regardless of how a change lands. This script is a FAST local
# PRE-FLIGHT, not a full CI mirror.
#
#   - As a pre-push HOOK (auto-detected): runs the FAST lane — fmt + clippy +
#     research-guard + `cargo check --workspace --all-targets` (compile/API-drift,
#     incl. pancetta-research examples) + cargo-deny. ~5 min.
#     The full test RUN is left to CI (it runs on the resulting push/PR).
#   - Run MANUALLY with no args for the FULL lane (adds the workspace test run)
#     when you want local certainty before a big/risky change.
#
# CI type-checks pancetta-research in the non-required Research Check lane.
# The always-on `cargo check --workspace --all-targets` here remains the
# local drift guard: it type-checks the research example call-sites so a
# decoder-API change can't silently break them (no codegen/linking of the dozens
# of example binaries, which is what used to make this gate ~40 min).
#
# Usage:
#   scripts/check.sh                # FULL lane (fast checks + workspace test run)
#   scripts/check.sh --fast         # FAST lane only (same as the hook)
#   scripts/check.sh --full         # force FULL lane even when run as a hook
#   scripts/check.sh --fix          # `cargo fmt --all` and `cargo clippy --fix`
#   scripts/check.sh --install-hook # symlink this script as the pre-push hook
#
# After --install-hook, every `git push` runs the FAST lane automatically.
# Skip it for one push with `git push --no-verify`.

set -euo pipefail

# When git runs this script as a pre-push hook it exports GIT_DIR (and sometimes
# GIT_WORK_TREE / GIT_INDEX_FILE / GIT_PREFIX). Those env vars OVERRIDE `git -C`
# repo discovery in every child process — cargo-deny's RustSec advisory-db
# auto-update shells out to `git -C ~/.cargo/advisory-dbs/... reset --hard
# FETCH_HEAD`, which with GIT_DIR leaked would hard-reset THIS repo's pushing
# branch instead (root-caused 2026-07-13 after six branch-clobber incidents;
# see docs/superpowers/plans/2026-07-13-fix-prepush-git-clobber.md).
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX

cd "$(git rev-parse --show-toplevel)"

FAST=0
FORCE_FULL=0
FIX=0
INSTALL_HOOK=0
# Hook auto-detection: when git runs this as a pre-push hook it passes the
# remote name as $1 and the URL as $2 (positional, non-flag args), with refs on
# stdin. A manual `scripts/check.sh` invocation has no positional args. So a
# positional arg ⇒ hook context ⇒ default to the FAST lane (CI is the full
# gate). `--full` overrides; `--fast` forces fast even when run manually.
HOOK_CONTEXT=0
for arg in "$@"; do
    case "$arg" in
        --fast)         FAST=1 ;;
        --full)         FORCE_FULL=1 ;;
        --fix)          FIX=1 ;;
        --install-hook) INSTALL_HOOK=1 ;;
        --*)            echo "Unknown flag: $arg" >&2; exit 2 ;;
        *)              HOOK_CONTEXT=1 ;;  # positional arg ⇒ pre-push hook context
    esac
done
# In hook context, default to FAST unless the operator forced --full.
if [[ "$HOOK_CONTEXT" -eq 1 && "$FORCE_FULL" -eq 0 ]]; then
    FAST=1
fi
# --full always wins (e.g. a manual `scripts/check.sh --full`).
if [[ "$FORCE_FULL" -eq 1 ]]; then
    FAST=0
fi

if [[ "$INSTALL_HOOK" -eq 1 ]]; then
    hook_path=".git/hooks/pre-push"
    target="../../scripts/check.sh"
    if [[ -L "$hook_path" || -f "$hook_path" ]]; then
        existing=$(readlink "$hook_path" 2>/dev/null || true)
        if [[ "$existing" == "$target" ]]; then
            echo "pre-push hook already installed at $hook_path → $target"
            exit 0
        fi
        echo "$hook_path already exists (not pointing at $target):" >&2
        ls -l "$hook_path" >&2
        echo "Refusing to overwrite. Remove it manually if you want to replace." >&2
        exit 2
    fi
    ln -s "$target" "$hook_path"
    chmod +x "$hook_path" 2>/dev/null || true
    echo "Installed pre-push hook: $hook_path → $target"
    echo "Every \`git push\` now runs the FAST lane (~5 min); CI is the full gate."
    echo "Run \`scripts/check.sh\` (no args) for the full local lane. \`git push --no-verify\` skips."
    exit 0
fi

run() {
    local label="$1"; shift
    printf '\n\033[1;36m== %s ==\033[0m\n' "$label"
    "$@"
}

# --- Fast lane (always runs, ~30 seconds) ----------------------------------

if [[ "$FIX" -eq 1 ]]; then
    run "fmt (fix)"     cargo fmt --all
else
    run "fmt"           cargo fmt --all -- --check
fi

# Match the CI Clippy job. The workspace lint table denies `dead_code`
# and `unused_imports` (PAN-626). Other warnings remain warnings.
# The workspace still carries pre-existing warnings (mostly minor:
# missing-docs, large-Result-variants) that are tracked but not gated.
# If we made `check.sh` stricter than CI, every contributor would
# trip the gap on day one. CI is the source of truth; if you want to
# drive warnings to zero, do it in CI first, then this script will
# happily inherit it.
run "clippy"            cargo clippy --workspace --features transmit

run "research guard-ci" ./scripts/research-env.sh --guard-ci

# --- Compile / drift lane (always; cheap with `check`) ----------------------
#
# `cargo check --workspace --all-targets` type-checks every crate's lib/bins AND
# all example AND **test** targets — including pancetta-research
# examples — so a struct/API change that breaks an example OR an integration-test
# call-site is caught here. (Was `--examples`, which compiled examples but NOT the
# `tests/` dirs — a `QsoManagerConfig` field added 2026-06-28 broke an integration
# test that the examples-only check missed and only CI caught; `--all-targets`
# closes that gap.) We `check` (not `build`/`test`): no codegen/linking of the
# dozens of example/test binaries and no test RUN (that's the FULL lane / CI).
run "compile all-targets (check)" cargo check --workspace --all-targets
# PAN-331: the station crate compiles without its default features, and the
# pancetta-ft8 default build (the one manta uses) compiles with its tests and
# examples. The workspace build above turns on `pancetta-ft8/transmit` for
# every crate (feature unification via pancetta-research), so it never builds
# pancetta-ft8 without it.
run "pancetta without default features (check)" cargo check -p pancetta --no-default-features
run "pancetta-ft8 default build, all targets (check)" cargo check -p pancetta-ft8 --all-targets

# --- Test lane (FULL only; CI runs this on every PR + main push) ------------
#
# The workspace test RUN is the expensive part. CI runs it authoritatively on
# every PR and every push to main — a push whose commit a merge group already
# verified at both heavy lanes skips it (PAN-367,
# docs/DECISIONS/config-and-platform.md) — so the hook (FAST) skips it; run
# the script manually (no args / --full) when you want local certainty.

if [[ "$FAST" -eq 0 ]]; then
    run "workspace tests"   cargo test --workspace --features transmit
    run "real TX worker tests" cargo test -p pancetta --features test-harness --test coord_sim --test tx_ptt_integration
    run "real TX worker clippy" cargo clippy -p pancetta --features test-harness --test coord_sim --test tx_ptt_integration
fi

# --- Supply-chain lane (~5 min on cold cache) ------------------------------
#
# Mirrors the CI Cargo Deny job (PAN-639). Bans, licenses and sources are
# absolute. Advisories fail only on a finding (RustSec id or yanked
# crate@version) that the locally fetched origin/main does not also have;
# `git fetch origin main` refreshes that ref, the hook never contacts the
# remote itself. Install the CI version once with
# `cargo install --locked --version 0.22.2 cargo-deny`; the comparison also
# needs `jq`. The absolute advisory scan main runs is
# `scripts/ci/deny-advisories.sh --absolute`.

if command -v cargo-deny >/dev/null 2>&1; then
    run "cargo deny (bans, licenses, sources)" cargo deny check bans licenses sources
    if ! deny_base=$(git rev-parse --verify --quiet 'refs/remotes/origin/main^{commit}'); then
        printf '\n\033[1;31m== cargo deny advisories: refs/remotes/origin/main is not available; run: git fetch origin main ==\033[0m\n' >&2
        exit 1
    fi
    run "cargo deny advisories (new relative to origin/main ${deny_base:0:12})" \
        bash scripts/ci/deny-advisories.sh --base "$deny_base"
else
    printf '\n\033[1;33m== cargo deny SKIPPED — install with `cargo install --locked --version 0.22.2 cargo-deny` ==\033[0m\n'
fi

printf '\n\033[1;32m== all checks passed ==\033[0m\n'
