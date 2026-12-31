#!/usr/bin/env bash
# PAN-639: offline tests for the Cargo Deny advisory gate.
#
# Runs scripts/ci/deny-advisories.sh, the deny job's advisory step from
# .github/workflows/ci.yml, Main Alert's issue step and scripts/check.sh
# against scratch Git trees and stub `cargo-deny`, `cargo` and `gh` commands.
# The live RustSec database changes daily, so advisory outcomes are pinned by
# the JSON Lines fixtures below, shaped as cargo-deny 0.22.2 writes them to
# stderr with `--format json` (REAL_TIME_0071 is one captured line, its long
# description trimmed). Re-capture them when CI's pinned cargo-deny changes.
#
# Each scratch tree carries its own report in .stub/: the stub prints the
# report of the tree it runs in, so a scan that read the wrong commit gives a
# wrong verdict. The stub also logs each call's tree, HEAD and deny.toml blob.
# Literal GitHub ${{ }} expression text is compared as data below; every
# literal is built so no single-quoted string carries a dollar.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
REPO_ROOT=$PWD
for tool in git jq ruby; do
  command -v "$tool" >/dev/null || { echo "FAIL: $tool is required" >&2; exit 1; }
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin" "$work/tmp"
export TMPDIR="$work/tmp"
STUB_LOG="$work/stub.log"
export STUB_LOG
: >"$STUB_LOG"
count=0
CURRENT=""

fail() {
  echo "FAIL: ${CURRENT:+$CURRENT: }$*" >&2
  [ -z "${OUT:-}" ] || printf '%s\n' "--- output ---" "$OUT" >&2
  exit 1
}

# --- stubs --------------------------------------------------------------------
cat >"$work/bin/cargo-deny" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
deny_blob=$(git hash-object deny.toml 2>/dev/null || echo none)
printf '%s|%s|%s|%s\n' "$PWD" "$(git rev-parse HEAD 2>/dev/null || echo none)" "$deny_blob" "$*" >>"$STUB_LOG"
case " $* " in
  *" fetch db "*)
    if [ -n "${STUB_DB_FAIL:-}" ]; then echo "error: failed to fetch advisory database" >&2; exit 1; fi
    exit 0 ;;
  *" fetch index "*)
    if [ -f .stub/fetch-fail ]; then echo "error: no matching package named anyhow found" >&2; exit 101; fi
    exit 0 ;;
  *" check advisories "*)
    [ ! -f .stub/advisories.jsonl ] || cat .stub/advisories.jsonl >&2
    exit "$(cat .stub/advisories.exit 2>/dev/null || echo 0)" ;;
  *" check bans licenses sources "*)
    [ ! -f .stub/policy.txt ] || cat .stub/policy.txt >&2
    exit "$(cat .stub/policy.exit 2>/dev/null || echo 0)" ;;
esac
echo "stub cargo-deny: unexpected arguments: $*" >&2
exit 64
STUB
cat >"$work/bin/cargo" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
if [ "${1:-}" = deny ]; then shift; exec cargo-deny "$@"; fi
printf 'cargo|%s\n' "$*" >>"$STUB_LOG"
STUB
chmod +x "$work/bin/cargo-deny" "$work/bin/cargo"
STUB_PATH="$work/bin:$PATH"

# --- cargo-deny 0.22.2 JSON Lines fixtures -------------------------------------
REAL_TIME_0071='{"fields":{"advisory":{"aliases":["CVE-2020-26235","GHSA-wcg3-cvx6-7396"],"categories":["code-execution","memory-corruption"],"collection":"crates","cvss":"CVSS:3.1/AV:L/AC:L/PR:N/UI:N/S:U/C:N/I:N/A:H","date":"2020-11-18","description":"### Impact (trimmed)","expect-deleted":false,"id":"RUSTSEC-2020-0071","informational":null,"keywords":["segfault"],"license":"CC0-1.0","package":"time","references":[],"related":[],"source":null,"title":"Potential segfault in the time crate","url":"https://github.com/time-rs/time/issues/293","withdrawn":null},"code":"vulnerability","graphs":[{"Krate":{"name":"time","version":"0.1.45"},"parents":[{"Krate":{"name":"scr","version":"0.1.0"}}]}],"labels":[{"column":1,"line":3,"message":"security vulnerability detected","span":"time 0.1.45 registry+https://github.com/rust-lang/crates.io-index"}],"message":"Potential segfault in the time crate","notes":["ID: RUSTSEC-2020-0071","Advisory: https://rustsec.org/advisories/RUSTSEC-2020-0071"],"severity":"error"},"type":"diagnostic"}'
REAL_DB_FETCH_ERROR='{"fields":{"level":"ERROR","message":"failed to fetch advisory database https://example.invalid/x with cli: failed to clone","timestamp":"2026-12-30T23:45:36.90032719Z"},"type":"log"}'

# adv <id> <crate> <version> [code]: one advisory error diagnostic.
adv() {
  jq -cn --arg id "$1" --arg n "$2" --arg v "$3" --arg code "${4:-vulnerability}" '{fields: {
    advisory: {aliases: [], categories: [], collection: "crates", date: "2026-11-17", "expect-deleted": false,
      id: $id, informational: (if $code == "vulnerability" then null else $code end), keywords: [],
      license: "CC0-1.0", package: $n, references: [], related: [], source: null,
      title: "Fixture advisory \($id)", url: "https://rustsec.org/advisories/\($id).html", withdrawn: null},
    code: $code,
    graphs: [{Krate: {name: $n, version: $v}, parents: [{Krate: {name: "pancetta", version: "0.1.0"}}]}],
    labels: [{column: 1, line: 3, message: "security vulnerability detected", span: "\($n) \($v) registry+https://github.com/rust-lang/crates.io-index"}],
    message: "Fixture advisory \($id)", notes: ["ID: \($id)"], severity: "error"}, type: "diagnostic"}'
}
# yank <crate> <version>: one yanked-crate error diagnostic (no advisory id).
yank() {
  jq -cn --arg n "$1" --arg v "$2" '{fields: {code: "yanked",
    graphs: [{Krate: {name: $n, version: $v}, parents: [{Krate: {name: "pancetta", version: "0.1.0"}}]}],
    labels: [{column: 1, line: 3, message: "yanked version", span: "\($n) \($v) registry+https://github.com/rust-lang/crates.io-index"}],
    message: "detected yanked crate (try `cargo update -p \($n)`)", severity: "error"}, type: "diagnostic"}'
}
# summary <errors> [warnings]
summary() {
  printf '{"fields":{"advisories":{"errors":%s,"helps":0,"notes":0,"warnings":%s}},"type":"summary"}\n' "$1" "${2:-0}"
}
NOT_DETECTED_WARNING='{"fields":{"code":"advisory-not-detected","labels":[],"message":"advisory was not encountered","severity":"warning"},"type":"diagnostic"}'

# --- scratch trees -------------------------------------------------------------
# new_repo <dir>: a repository on `main` whose first commit carries the gate
# script, a workspace manifest, a lockfile, deny.toml and an empty clean report.
new_repo() {
  local dir="$1"
  git init -q -b main "$dir"
  git -C "$dir" config user.email test@example.invalid
  git -C "$dir" config user.name test
  git -C "$dir" config commit.gpgsign false
  mkdir -p "$dir/scripts/ci" "$dir/.stub" "$dir/src"
  cp "$REPO_ROOT/scripts/ci/deny-advisories.sh" "$dir/scripts/ci/"
  printf '[workspace]\nmembers = []\n' >"$dir/Cargo.toml"
  printf '# lock\nversion = 4\n' >"$dir/Cargo.lock"
  printf '[advisories]\nignore = []\n' >"$dir/deny.toml"
  report "$dir" 0 <<<"$(summary 0)"
}
# report <dir> <exit>: stdin becomes the tree's advisory report.
report() {
  cat >"$1/.stub/advisories.jsonl"
  echo "$2" >"$1/.stub/advisories.exit"
}
commit() {
  git -C "$1" add -A
  git -C "$1" commit -qm "$2"
  git -C "$1" rev-parse HEAD
}
code_change() {
  echo "// $2" >>"$1/src/lib.rs"
  commit "$1" "code: $2"
}

# gate <dir> <args...>: run the gate script in <dir>; sets OUT and STATUS.
gate() {
  local dir="$1"
  shift
  : >"$STUB_LOG"
  set +e
  OUT=$(cd "$dir" && PATH="$STUB_PATH" GITHUB_ACTIONS="${GA:-}" GITHUB_OUTPUT="${GH_OUT:-}" \
    bash scripts/ci/deny-advisories.sh "$@" 2>&1)
  STATUS=$?
  set -e
}
expect_status() { [ "$STATUS" -eq "$1" ] || fail "expected exit $1, got $STATUS"; }
expect_out() { grep -qF -- "$1" <<<"$OUT" || fail "output lacks: $1"; }
expect_no_out() { ! grep -qF -- "$1" <<<"$OUT" || fail "output must not contain: $1"; }
# expect_clean <dir>: no leftover base worktree or temporary directory.
expect_clean() {
  [ "$(git -C "$1" worktree list | wc -l)" -eq 1 ] || fail "base worktree left behind: $(git -C "$1" worktree list)"
  [ -z "$(ls -A "$TMPDIR")" ] || fail "temporary files left behind: $(ls -A "$TMPDIR")"
}
# scans_read <head_dir> <head_sha> <base_sha>: the head scan ran in the head
# tree at head_sha and the base scan in a temporary worktree at base_sha, both
# offline, and the database was fetched once, from head.
scans_read() {
  local head_dir="$1" head_sha="$2" base_sha="$3" checks
  # Zero matching scans is a failure asserted below; the empty value is kept.
  checks=$(grep -F '|--offline --locked --log-level warn --all-features --format json --manifest-path ./Cargo.toml check advisories' "$STUB_LOG" || :)
  [ "$(wc -l <<<"$checks")" -eq 2 ] || fail "expected two offline advisory scans: $(cat "$STUB_LOG")"
  grep -qF "$head_dir|$head_sha|" <<<"$checks" || fail "no scan of head $head_sha in $head_dir: $checks"
  grep -E "^$TMPDIR/deny-advisories\.[^/|]+/base\|$base_sha\|" <<<"$checks" >/dev/null ||
    fail "no scan of base $base_sha in a temporary worktree: $checks"
  [ "$(grep -c '|fetch db$' "$STUB_LOG")" -eq 1 ] || fail "advisory database not fetched exactly once"
  grep -qF "$head_dir|$head_sha|" <(grep '|fetch db$' "$STUB_LOG") || fail "database not fetched from head"
  [ "$(grep -c '|--locked --all-features fetch index$' "$STUB_LOG")" -eq 2 ] || fail "index not primed for both trees"
}
pass() {
  count=$((count + 1))
  echo "ok - $CURRENT"
}

# --- pr-grandfathers-existing-id ----------------------------------------------
CURRENT="pr-grandfathers-existing-id"
r="$work/pr"
new_repo "$r"
report "$r" 1 <<EOF
$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)
$(adv RUSTSEC-2026-0620 curve25519-dalek 4.1.3)
$(adv RUSTSEC-2026-0620 curve25519-dalek 5.0.0)
$NOT_DETECTED_WARNING
$(summary 3 1)
EOF
base=$(commit "$r" "main with an advisory published since it merged")
git -C "$r" checkout -q -b feature
head=$(code_change "$r" "a code-only change")
# main has since moved on (the advisory fixed); the PR still compares with its event base.
git -C "$r" checkout -q main
report "$r" 0 <<<"$(summary 0)"
newer=$(commit "$r" "main fixed later")
git -C "$r" update-ref refs/remotes/origin/main "$newer"
git -C "$r" checkout -q feature
git -C "$r" diff --quiet "$base" "$head" -- Cargo.toml Cargo.lock deny.toml || fail "fixture changed dependency inputs"
gate "$r" --base "$base"
expect_status 0
expect_out "RUSTSEC-2026-0543 already on main (chrono@0.4.38)"
expect_out "RUSTSEC-2026-0620 already on main (curve25519-dalek@4.1.3, curve25519-dalek@5.0.0)"
expect_out "no new finding relative to base"
expect_no_out "New advisory finding"
scans_read "$r" "$head" "$base"
expect_clean "$r"
pass

# --- merge-group-grandfathers-existing-id -------------------------------------
CURRENT="merge-group-grandfathers-existing-id"
r="$work/mg"
new_repo "$r"
report "$r" 1 <<EOF
$(adv RUSTSEC-2026-0620 curve25519-dalek 4.1.3)
$(yank tokio-util 0.7.99)
$(summary 2)
EOF
mg_base=$(commit "$r" "main tip when the merge group formed")
git -C "$r" checkout -q -b gh-readonly-queue/main/pr-1
code_change "$r" "first queued PR" >/dev/null
mg_head=$(code_change "$r" "second queued PR")
git -C "$r" checkout -q main
report "$r" 0 <<<"$(summary 0)"
git -C "$r" update-ref refs/remotes/origin/main "$(commit "$r" "main moved since the event")"
git -C "$r" checkout -q gh-readonly-queue/main/pr-1
gate "$r" --base "$mg_base"
expect_status 0
expect_out "RUSTSEC-2026-0620 already on main (curve25519-dalek@4.1.3)"
expect_out "yanked:tokio-util@0.7.99 already on main (tokio-util@0.7.99)"
expect_out "(2 already on main)"
scans_read "$r" "$mg_head" "$mg_base"
expect_clean "$r"
pass

# --- new-id-fails ----------------------------------------------------------------
CURRENT="new-id-fails"
r="$work/new"
new_repo "$r"
report "$r" 1 <<EOF
$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)
$(adv RUSTSEC-2026-0592 url 2.5.0)
$(summary 2)
EOF
base=$(commit "$r" "main with two advisories")
git -C "$r" checkout -q -b adds-time
echo 'time = "=0.1.45"' >>"$r/Cargo.lock"
report "$r" 1 <<EOF
$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)
$REAL_TIME_0071
$(summary 2)
EOF
head=$(commit "$r" "lockfile adds time 0.1.45 and drops url")
GA=true gate "$r" --base "$base"
expect_status 1
expect_out "New advisory finding RUSTSEC-2020-0071 (time@0.1.45): Potential segfault in the time crate"
expect_out "::error title=New Cargo Deny advisory RUSTSEC-2020-0071::"
expect_out "RUSTSEC-2026-0543 already on main (chrono@0.4.38)"
expect_out "RUSTSEC-2026-0592 no longer present"
expect_out "1 new finding(s) relative to base"
scans_read "$r" "$head" "$base"
expect_clean "$r"
# An empty successful base report: every head finding is new.
r="$work/new-empty"
new_repo "$r"
base=$(commit "$r" "clean main")
report "$r" 1 <<<"$REAL_TIME_0071"$'\n'"$(summary 1)"
commit "$r" "adds time" >/dev/null
gate "$r" --base "$base"
expect_status 1
expect_out "New advisory finding RUSTSEC-2020-0071 (time@0.1.45)"
expect_clean "$r"
# A removed finding alone passes.
git -C "$r" checkout -q -b removes "$(git -C "$r" rev-parse HEAD)"
report "$r" 0 <<<"$(summary 0)"
commit "$r" "drops time" >/dev/null
gate "$r" --base "$(git -C "$r" rev-parse HEAD~1)"
expect_status 0
expect_out "RUSTSEC-2020-0071 no longer present"
pass

# --- main-absolute ---------------------------------------------------------------
CURRENT="main-absolute"
r="$work/abs"
new_repo "$r"
report "$r" 1 <<EOF
$(adv RUSTSEC-2026-0620 curve25519-dalek 5.0.0)
$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)
$(adv RUSTSEC-2026-0620 curve25519-dalek 4.1.3)
$(yank tokio-util 0.7.99)
$(summary 4)
EOF
commit "$r" "main carrying advisories that predate this push" >/dev/null
GH_OUT="$work/abs.out"
: >"$GH_OUT"
GA=true gate "$r" --absolute
expect_status 1
expect_out "Advisory finding RUSTSEC-2026-0543 (chrono@0.4.38)"
expect_out "Advisory finding RUSTSEC-2026-0620 (curve25519-dalek@4.1.3, curve25519-dalek@5.0.0)"
expect_out "Advisory finding yanked:tokio-util@0.7.99 (tokio-util@0.7.99)"
expect_out "::error title=Cargo Deny advisory RUSTSEC-2026-0543::"
[ "$(cat "$GH_OUT")" = "ids=RUSTSEC-2026-0543, RUSTSEC-2026-0620" ] || fail "ids output: $(cat "$GH_OUT")"
[ "$(wc -l <"$STUB_LOG")" -eq 1 ] || fail "absolute mode must make exactly one scan: $(cat "$STUB_LOG")"
grep -qF "$r|$(git -C "$r" rev-parse HEAD)|" "$STUB_LOG" || fail "absolute scan did not read head"
grep -qF '|--locked --log-level warn --all-features --format json --manifest-path ./Cargo.toml check advisories' "$STUB_LOG" ||
  fail "absolute scan must be online: $(cat "$STUB_LOG")"
expect_clean "$r"
# A yank alone fails main but publishes no RustSec id.
report "$r" 1 <<<"$(yank tokio-util 0.7.99)"$'\n'"$(summary 1)"
commit "$r" "yank only" >/dev/null
: >"$GH_OUT"
gate "$r" --absolute
expect_status 1
[ ! -s "$GH_OUT" ] || fail "a yank must not publish an id: $(cat "$GH_OUT")"
# A clean main passes and publishes nothing.
report "$r" 0 <<<"$(summary 0)"
commit "$r" "clean" >/dev/null
gate "$r" --absolute
expect_status 0
expect_out "Cargo Deny advisories ok: no finding"
[ ! -s "$GH_OUT" ] || fail "a clean main must not publish ids"
GH_OUT=""
pass

# --- yanked-version ----------------------------------------------------------------
CURRENT="yanked-version"
r="$work/yank"
new_repo "$r"
report "$r" 1 <<<"$(yank foo 1.0.0)"$'\n'"$(summary 1)"
base=$(commit "$r" "main locks yanked foo 1.0.0")
git -C "$r" checkout -q -b same
code_change "$r" "same yank" >/dev/null
gate "$r" --base "$base"
expect_status 0
expect_out "yanked:foo@1.0.0 already on main (foo@1.0.0)"
git -C "$r" checkout -q -b other "$base"
report "$r" 1 <<<"$(yank foo 1.0.0)"$'\n'"$(yank foo 1.0.1)"$'\n'"$(summary 2)"
commit "$r" "also locks yanked foo 1.0.1" >/dev/null
gate "$r" --base "$base"
expect_status 1
expect_out "New advisory finding yanked:foo@1.0.1 (foo@1.0.1)"
expect_out "yanked:foo@1.0.0 already on main"
expect_clean "$r"
pass

# --- removed-ignore ----------------------------------------------------------------
CURRENT="removed-ignore"
r="$work/ignore"
new_repo "$r"
printf '[advisories]\nignore = [\n  { id = "RUSTSEC-2026-0592", reason = "owner-approved" },\n]\n' >"$r/deny.toml"
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$(summary 1)"
base=$(commit "$r" "main ignores RUSTSEC-2026-0592")
git -C "$r" checkout -q -b drop-ignore
printf '[advisories]\nignore = []\n' >"$r/deny.toml"
report "$r" 1 <<EOF
$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)
$(adv RUSTSEC-2026-0592 url 2.5.0)
$(summary 2)
EOF
head=$(commit "$r" "removes the ignore")
gate "$r" --base "$base"
expect_status 1
expect_out "New advisory finding RUSTSEC-2026-0592 (url@2.5.0)"
expect_out "RUSTSEC-2026-0543 already on main"
# Each scan ran under its own tree's deny.toml.
base_blob=$(git -C "$r" rev-parse "$base:deny.toml")
head_blob=$(git -C "$r" rev-parse "$head:deny.toml")
grep -qE "/base\|$base\|$base_blob\|.*check advisories$" "$STUB_LOG" || fail "base scan did not read base deny.toml"
grep -qF "$r|$head|$head_blob|" "$STUB_LOG" || fail "head scan did not read head deny.toml"
expect_clean "$r"
pass

# --- invalid-scan-fails-closed -------------------------------------------------------
CURRENT="invalid-scan-fails-closed"
r="$work/invalid"
new_repo "$r"
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$(summary 1)"
base=$(commit "$r" "main")
git -C "$r" checkout -q -b pr
# invalid_head <expected diagnostic> <exit>: stdin is the head report.
invalid_head() {
  local want="$1" code="$2"
  git -C "$r" checkout -q -B pr "$base"
  report "$r" "$code"
  commit "$r" "broken head report" >/dev/null
  gate "$r" --base "$base"
  expect_status 2
  expect_out "$want"
  expect_no_out "Cargo Deny advisories ok"
  expect_clean "$r"
}
gate "$r" --base 0123456789abcdef0123456789abcdef01234567
expect_status 2
expect_out "base commit '0123456789abcdef0123456789abcdef01234567' is not available in this clone"
[ ! -s "$STUB_LOG" ] || fail "an unavailable base must stop before any scan"
expect_clean "$r"
invalid_head "head scan failed: malformed JSON line: {not json" 1 <<<"{not json"$'\n'"$(summary 0)"
invalid_head "head scan failed: cargo-deny error: failed to fetch advisory database" 1 <<<"$REAL_DB_FETCH_ERROR"
invalid_head "head scan failed: expected one advisories summary line, found 0" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"
invalid_head "head scan failed: unexpected error diagnostic code index-failure" 1 <<EOF
{"fields":{"code":"index-failure","labels":[],"message":"unable to check for yanked crates","severity":"error"},"type":"diagnostic"}
$(summary 1)
EOF
invalid_head "head scan failed: summary counts 3 advisory errors but the report has 1" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$(summary 3)"
invalid_head "head scan failed: cargo-deny exited 0 with 1 error diagnostics" 0 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$(summary 1)"
invalid_head "head scan failed: cargo-deny exited 1 without an error diagnostic" 1 <<<"$(summary 0)"
invalid_head "head scan failed: cargo-deny exited 101" 101 <<<"$(summary 0)"
invalid_head "head scan failed: vulnerability diagnostic without a valid advisory id" 1 <<EOF
$(adv RUSTSEC-2026-0543 chrono 0.4.38 | jq -c 'del(.fields.advisory.id)')
$(summary 1)
EOF
invalid_head "head scan failed: yanked diagnostic without a valid crate name and version" 1 <<EOF
$(yank 'bad name' 1.0.0)
$(summary 1)
EOF
# A failed index fetch in the base tree (a crate the head removed).
git -C "$r" checkout -q -B broken-base "$base"
touch "$r/.stub/fetch-fail"
broken_base=$(commit "$r" "base whose crates cannot be fetched")
git -C "$r" checkout -q -B pr "$broken_base"
rm "$r/.stub/fetch-fail"
commit "$r" "head" >/dev/null
gate "$r" --base "$broken_base"
expect_status 2
expect_out "cargo-deny --locked --all-features fetch index failed in the base tree"
expect_out "no matching package named anyhow found"
expect_clean "$r"
# A failed database fetch.
: >"$STUB_LOG"
set +e
OUT=$(cd "$r" && PATH="$STUB_PATH" STUB_DB_FAIL=1 bash scripts/ci/deny-advisories.sh --base "$base" 2>&1)
STATUS=$?
set -e
expect_status 2
expect_out "cargo-deny fetch db failed in the head tree"
expect_clean "$r"
# A broken base report fails even when head is fine.
git -C "$r" checkout -q -B broken-report "$base"
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"
bad_base=$(commit "$r" "base report without summary")
git -C "$r" checkout -q -B pr "$bad_base"
report "$r" 0 <<<"$(summary 0)"
commit "$r" "clean head" >/dev/null
gate "$r" --base "$bad_base"
expect_status 2
expect_out "base scan failed: expected one advisories summary line, found 0"
expect_clean "$r"
# Absolute mode: a tool failure publishes no id.
GH_OUT="$work/invalid.out"
: >"$GH_OUT"
git -C "$r" checkout -q -B main-broken "$base"
report "$r" 1 <<<"$REAL_DB_FETCH_ERROR"
commit "$r" "main scan fails" >/dev/null
gate "$r" --absolute
expect_status 2
[ ! -s "$GH_OUT" ] || fail "a tool failure must not publish ids: $(cat "$GH_OUT")"
GH_OUT=""
# Usage errors.
gate "$r"
expect_status 2
gate "$r" --base
expect_status 2
expect_out "--base needs a commit"
gate "$r" --absolute --base "$base"
expect_status 2
pass

# --- workflow helpers ------------------------------------------------------------------
CI_YML="$REPO_ROOT/.github/workflows/ci.yml"
ALERT_YML="$REPO_ROOT/.github/workflows/main-alert.yml"
# yaml <file> <ruby expression over w>: prints the value (strings raw, else JSON).
yaml() {
  ruby -E UTF-8:UTF-8 -ryaml -rjson -e '
    w = YAML.load_file(ARGV[0])
    v = eval(ARGV[1])
    puts(v.is_a?(String) ? v : JSON.generate(v))' "$1" "$2"
}
deny_step() { yaml "$CI_YML" "w['jobs']['deny']['steps'].find { |s| s['id'] == '$1' }"; }
# gh_if <expression> <ruby hash of term => value>: evaluates a GitHub `if:`
# built only from the given comparisons, always(), !cancelled(), && and ||.
gh_if() {
  ruby -e '
    expr = ARGV[0].sub(/\A\$\{\{\s*/, "").sub(/\s*\}\}\z/, "")
    eval(ARGV[1]).each { |term, value| expr = expr.gsub(term, value.to_s) }
    expr = expr.gsub("!cancelled()", "true").gsub("always()", "true")
    rest = expr.gsub(/true|false|&&|\|\||[()!\s]/, "")
    abort("unknown term in if: #{rest}") unless rest.empty?
    puts(eval(expr) ? "true" : "false")' "$1" "$2"
}

# --- event-routing ----------------------------------------------------------------------
CURRENT="event-routing"
step=$(deny_step advisories)
step_run=$(jq -r .run <<<"$step")
expected_env=$(cat <<'EOF'
{"EVENT_NAME":"${{ github.event_name }}","PR_BASE_SHA":"${{ github.event.pull_request.base.sha }}","MERGE_GROUP_BASE_SHA":"${{ github.event.merge_group.base_sha }}"}
EOF
)
[ "$(jq -c .env <<<"$step")" = "$expected_env" ] ||
  fail "advisory step env changed: $(jq -c .env <<<"$step")"
! grep -qF "\${{" <<<"$step_run" || fail "the advisory step run must not interpolate expressions"
! grep -q 'origin/main' <<<"$step_run" || fail "CI must compare with the event base, never origin/main"
[ "$(jq -r '."continue-on-error" // false' <<<"$step")" = false ] || fail "advisory step must not continue on error"
[ "$(yaml "$CI_YML" "w['jobs']['deny']['outputs']")" = "{\"advisory_ids\":\"\${{ steps.advisories.outputs.ids }}\"}" ] ||
  fail "deny must publish the advisory ids as a job output"
checkout=$(deny_step checkout)
[ "$(jq -r '.with."fetch-depth"' <<<"$checkout")" = "\${{ (github.event_name == 'pull_request' || github.event_name == 'merge_group') && '0' || '1' }}" ] ||
  fail "comparison events need a full checkout: $(jq -c .with <<<"$checkout")"
# The deny job runs on every main push, even when the change filter is false.
deny_if=$(yaml "$CI_YML" "w['jobs']['deny']['if']")
for row in "push:false:true" "push:true:true" "pull_request:false:false" "pull_request:true:true" "schedule::true" "workflow_dispatch::true"; do
  IFS=':' read -r event code want <<<"$row"
  got=$(gh_if "$deny_if" "{\"needs.changes.outputs.code == 'true'\" => ('$code' == 'true'),
    \"needs.changes.outputs.merge_group_notes_only != 'true'\" => true}.merge(
      %w[push pull_request schedule workflow_dispatch merge_group].to_h { |e| [\"github.event_name == '#{e}'\", e == '$event'] })")
  [ "$got" = "$want" ] || fail "deny if for $event (code=$code): $got, want $want"
done
# Run the shipped step against a PR head whose base has an advisory and whose
# local origin/main has moved to a commit without it.
r="$work/route"
new_repo "$r"
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$(summary 1)"
event_base=$(commit "$r" "event base")
git -C "$r" checkout -q -b pr
pr_head=$(code_change "$r" "code only")
git -C "$r" checkout -q -b pr-new
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$REAL_TIME_0071"$'\n'"$(summary 2)"
new_head=$(commit "$r" "adds time")
git -C "$r" checkout -q main
report "$r" 0 <<<"$(summary 0)"
git -C "$r" update-ref refs/remotes/origin/main "$(commit "$r" "main moved since the event")"
# route <ref> <event> <pr base> <merge-group base>
route() {
  git -C "$r" checkout -q "$1"
  : >"$STUB_LOG"
  set +e
  OUT=$(cd "$r" && PATH="$STUB_PATH" EVENT_NAME="$2" PR_BASE_SHA="$3" MERGE_GROUP_BASE_SHA="$4" bash -c "$step_run" 2>&1)
  STATUS=$?
  set -e
}
route "$pr_head" pull_request "$event_base" ""
expect_status 0
expect_out "RUSTSEC-2026-0543 already on main (chrono@0.4.38)"
expect_out "with base $event_base"
scans_read "$r" "$pr_head" "$event_base"
route "$pr_head" merge_group "" "$event_base"
expect_status 0
expect_out "RUSTSEC-2026-0543 already on main"
scans_read "$r" "$pr_head" "$event_base"
route "$new_head" pull_request "$event_base" ""
expect_status 1
expect_out "New advisory finding RUSTSEC-2020-0071 (time@0.1.45)"
route "$new_head" merge_group "" "$event_base"
expect_status 1
expect_out "New advisory finding RUSTSEC-2020-0071"
for event in push schedule workflow_dispatch; do
  route "$pr_head" "$event" "" ""
  expect_status 1
  expect_out "Absolute advisory check of $pr_head ($event)"
  expect_out "Advisory finding RUSTSEC-2026-0543 (chrono@0.4.38)"
  ! grep -q -- '--offline\|fetch' "$STUB_LOG" || fail "$event must run the absolute online scan only"
done
route "$pr_head" pull_request "" ""
expect_status 1
expect_out "the pull_request event carries no base commit"
[ ! -s "$STUB_LOG" ] || fail "a missing event base must not scan"
route "$pr_head" merge_group "" ""
expect_status 1
expect_out "the merge_group event carries no base commit"
route "$pr_head" release "" ""
expect_status 1
expect_out "no advisory rule for event 'release'"
expect_clean "$r"
# The report job runs only after a failed deny with ids on a main push or schedule.
report_if=$(yaml "$CI_YML" "w['jobs']['deny-advisory-report']['if']")
for row in "push|failure|RUSTSEC-1|true" "schedule|failure|RUSTSEC-1|true" "push|failure||false" \
  "push|success||false" "pull_request|failure|RUSTSEC-1|false" "merge_group|failure|RUSTSEC-1|false" \
  "workflow_dispatch|failure|RUSTSEC-1|false" "push|cancelled||false"; do
  IFS='|' read -r event result ids want <<<"$row"
  got=$(gh_if "$report_if" "{\"needs.deny.result == 'failure'\" => ('$result' == 'failure'),
    \"needs.deny.outputs.advisory_ids != ''\" => ('$ids' != '')}.merge(
      %w[push pull_request schedule workflow_dispatch merge_group].to_h { |e| [\"github.event_name == '#{e}'\", e == '$event'] })")
  [ "$got" = "$want" ] || fail "report job if for $event/$result/$ids: $got, want $want"
done
pass

# --- absolute-policy-command -----------------------------------------------------------
CURRENT="absolute-policy-command"
policy=$(yaml "$CI_YML" "w['jobs']['deny']['steps'].find { |s| s['uses'].to_s.start_with?('EmbarkStudios/cargo-deny-action@') }")
[ "$(jq -r .uses <<<"$policy")" = "EmbarkStudios/cargo-deny-action@bb119f768ea239e765aeaef5769558d4f21213aa" ] ||
  fail "the pinned cargo-deny action changed: $(jq -r .uses <<<"$policy")"
[ "$(jq -c .with <<<"$policy")" = '{"command":"check bans licenses sources"}' ] ||
  fail "the policy step must run exactly check bans licenses sources: $(jq -c .with <<<"$policy")"
[ "$(jq -r '.if // "none"' <<<"$policy")" = none ] || fail "the policy step must run on every event"
[ "$(jq -r '."continue-on-error" // false' <<<"$policy")" = false ] || fail "the policy step must not continue on error"
[ "$(yaml "$CI_YML" "w['jobs']['deny']['steps'].count { |s| s['uses'].to_s.start_with?('EmbarkStudios/cargo-deny-action@') }")" = 1 ] ||
  fail "exactly one cargo-deny action step"
[ "$(yaml "$CI_YML" "w['jobs']['deny']['steps'].count { |s| s['continue-on-error'] }")" = 0 ] ||
  fail "no deny step may continue on error"
[ "$(yaml "$CI_YML" "w['jobs']['deny']['name']")" = "Cargo Deny" ] || fail "deny job renamed"
grep -qxF '    run "cargo deny (bans, licenses, sources)" cargo deny check bans licenses sources' "$REPO_ROOT/scripts/check.sh" ||
  fail "scripts/check.sh must run the absolute policy check"
! grep -q 'check bans licenses sources advisories' "$REPO_ROOT/scripts/check.sh" "$CI_YML" ||
  fail "advisories must not run inside the absolute policy check"
pass

# --- absolute-policy-failure ------------------------------------------------------------
CURRENT="absolute-policy-failure"
# The advisory steps run after a failed policy step, but not after a failed checkout.
for id in toolchain install-deny advisories; do
  cond=$(jq -r .if <<<"$(deny_step "$id")")
  for row in "success|success|success|true" "success|failure|failure|false" "failure|success|success|false"; do
    IFS='|' read -r checkout_outcome toolchain_outcome install_outcome want <<<"$row"
    [ "$id" = advisories ] || want=$([ "$checkout_outcome" = success ] && echo true || echo false)
    got=$(gh_if "$cond" "{\"steps.checkout.outcome == 'success'\" => ('$checkout_outcome' == 'success'),
      \"steps.toolchain.outcome == 'success'\" => ('$toolchain_outcome' == 'success'),
      \"steps.install-deny.outcome == 'success'\" => ('$install_outcome' == 'success')}")
    [ "$got" = "$want" ] || fail "$id if with checkout=$checkout_outcome toolchain=$toolchain_outcome install=$install_outcome: $got"
  done
done
policy_cmd=$(jq -r .with.command <<<"$policy")
# simulate_deny <dir> <event> <pr base>: the policy step, then the advisory
# step, as the deny job runs them; prints "<policy exit> <advisory exit>".
simulate_deny() {
  local dir="$1" event="$2" pr_base="$3" p=0 a=0 policy_args
  read -r -a policy_args <<<"$policy_cmd"
  (cd "$dir" && PATH="$STUB_PATH" cargo-deny "${policy_args[@]}") >"$work/policy.out" 2>&1 || p=$?
  (cd "$dir" && PATH="$STUB_PATH" EVENT_NAME="$event" PR_BASE_SHA="$pr_base" MERGE_GROUP_BASE_SHA="" \
    GITHUB_OUTPUT="${GH_OUT:-}" bash -c "$step_run") >"$work/advisory.out" 2>&1 || a=$?
  echo "$p $a"
}
RING_LICENSE='error[unlicensed]: ring = 0.16.20 is unlicensed
licenses FAILED'
r="$work/license"
new_repo "$r"
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$(summary 1)"
base=$(commit "$r" "main with an advisory")
git -C "$r" checkout -q -b adds-ring
printf '%s\n' "$RING_LICENSE" >"$r/.stub/policy.txt"
echo 4 >"$r/.stub/policy.exit"
commit "$r" "adds ring 0.16.20 under no license" >/dev/null
read -r p a <<<"$(simulate_deny "$r" pull_request "$base")"
[ "$p" -eq 4 ] || fail "a licence outside the allow list must fail the policy step (exit $p)"
[ "$a" -eq 0 ] || fail "advisories equal to base must pass (exit $a)"
grep -qF 'ring = 0.16.20 is unlicensed' "$work/policy.out" || fail "native licence diagnostic lost"
grep -qF 'RUSTSEC-2026-0543 already on main' "$work/advisory.out" || fail "advisory step did not run after the policy failure"
# A ban or source failure fails the same step.
printf 'error[banned]: crate openssl = 0.10.0 is explicitly banned\nbans FAILED\n' >"$r/.stub/policy.txt"
echo 2 >"$r/.stub/policy.exit"
commit "$r" "adds a banned crate" >/dev/null
read -r p _ <<<"$(simulate_deny "$r" pull_request "$base")"
[ "$p" -ne 0 ] || fail "a ban failure must fail the policy step"
printf 'error[source-not-allowed]: crate foo = 1.0.0 source not allowed\nsources FAILED\n' >"$r/.stub/policy.txt"
echo 8 >"$r/.stub/policy.exit"
commit "$r" "adds a git source" >/dev/null
read -r p _ <<<"$(simulate_deny "$r" pull_request "$base")"
[ "$p" -ne 0 ] || fail "a source failure must fail the policy step"
# Mixed licence and advisory failure on a main push: both fail, the ids reach the report job.
git -C "$r" checkout -q main
printf '%s\n' "$RING_LICENSE" >"$r/.stub/policy.txt"
echo 4 >"$r/.stub/policy.exit"
commit "$r" "main: licence failure and an advisory" >/dev/null
GH_OUT="$work/mixed.out"
: >"$GH_OUT"
read -r p a <<<"$(simulate_deny "$r" push "")"
if [ "$p" -ne 4 ] || [ "$a" -ne 1 ]; then fail "mixed failure on main: policy $p advisory $a"; fi
[ "$(cat "$GH_OUT")" = "ids=RUSTSEC-2026-0543" ] || fail "mixed failure must still publish the id: $(cat "$GH_OUT")"
# Licence-only failure on main: deny fails, no id, no report job.
report "$r" 0 <<<"$(summary 0)"
commit "$r" "main: licence failure only" >/dev/null
: >"$GH_OUT"
read -r p a <<<"$(simulate_deny "$r" push "")"
if [ "$p" -ne 4 ] || [ "$a" -ne 0 ] || [ -s "$GH_OUT" ]; then
  fail "licence-only failure on main: policy $p advisory $a ids $(cat "$GH_OUT")"
fi
# A pure tool failure on main: deny fails, no id.
echo 0 >"$r/.stub/policy.exit"
report "$r" 1 <<<"$REAL_DB_FETCH_ERROR"
commit "$r" "main: advisory database unavailable" >/dev/null
: >"$GH_OUT"
read -r p a <<<"$(simulate_deny "$r" push "")"
if [ "$p" -ne 0 ] || [ "$a" -ne 2 ] || [ -s "$GH_OUT" ]; then
  fail "tool failure on main: policy $p advisory $a ids $(cat "$GH_OUT")"
fi
GH_OUT=""
# A failed deny fails the required CI check; deny stays in its needs.
[ "$(yaml "$CI_YML" "w['jobs']['ci']['needs'].include?('deny')")" = true ] || fail "CI must need deny"
[ "$(yaml "$CI_YML" "w['jobs']['ci']['needs'].include?('deny-advisory-report')")" = false ] ||
  fail "the report job must not join the required CI check"
ci_run=$(yaml "$CI_YML" "w['jobs']['ci']['steps'][0]['run']")
for results in '["success","failure","skipped"]' '["success","success","skipped"]'; do
  set +e
  bash -c "${ci_run//'${{ toJSON(needs.*.result) }}'/$results}" >/dev/null 2>&1
  status=$?
  set -e
  case "$results" in
    *failure*) [ "$status" -ne 0 ] || fail "CI passed with a failed deny" ;;
    *) [ "$status" -eq 0 ] || fail "CI failed with no failed job" ;;
  esac
done
pass

# --- main-alert-issue-lifecycle --------------------------------------------------------
CURRENT="main-alert-issue-lifecycle"
# The ids a real absolute run publishes, through the report job's name template.
r="$work/alert-ids"
new_repo "$r"
report "$r" 1 <<EOF
$(adv RUSTSEC-2026-0620 curve25519-dalek 4.1.3)
$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)
$(summary 2)
EOF
commit "$r" "main with two advisories" >/dev/null
GH_OUT="$work/alert.out"
: >"$GH_OUT"
gate "$r" --absolute
expect_status 1
ids=$(sed -n 's/^ids=//p' "$GH_OUT")
GH_OUT=""
[ "$ids" = "RUSTSEC-2026-0543, RUSTSEC-2026-0620" ] || fail "published ids: $ids"
[ "$(yaml "$CI_YML" "w['jobs']['deny-advisory-report']['permissions']")" = '{}' ] || fail "report job must hold no permission"
[ "$(yaml "$CI_YML" "w['jobs']['deny-advisory-report']['needs']")" = deny ] || fail "report job must need deny"
[ "$(yaml "$CI_YML" "w['jobs']['deny-advisory-report']['steps'].any? { |s| s['uses'] }")" = false ] ||
  fail "report job must not check out or call an action"
name_tpl=$(yaml "$CI_YML" "w['jobs']['deny-advisory-report']['name']")
advisory_ids_expr="\${{ needs.deny.outputs.advisory_ids }}"
[ "$name_tpl" = "Cargo Deny advisories ($advisory_ids_expr)" ] || fail "report job name: $name_tpl"
report_job="${name_tpl//"$advisory_ids_expr"/$ids}"
report_run=$(yaml "$CI_YML" "w['jobs']['deny-advisory-report']['steps'][0]['run']")
set +e
OUT=$(IDS="$ids" bash -c "$report_run" 2>&1)
STATUS=$?
set -e
expect_status 1
expect_out "RUSTSEC-2026-0543, RUSTSEC-2026-0620"

alert_step=$(yaml "$ALERT_YML" "w['jobs']['alert']['steps'][0]")
alert_run=$(jq -r .run <<<"$alert_step")
st="$work/gh"
mkdir -p "$st"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
st="$GH_STATE"
printf '%s\x1f' "$@" >>"$st/calls"
printf '\n' >>"$st/calls"
jqf=""
args=()
while [ $# -gt 0 ]; do
  case "$1" in
    --jq) jqf="$2"; shift 2 ;;
    --paginate) shift ;;
    *) args+=("$1"); shift ;;
  esac
done
emit() { if [ -n "$jqf" ]; then jq -r "$jqf"; else cat; fi; }
opt() { local want="$1"; shift; while [ $# -gt 0 ]; do [ "$1" = "$want" ] && { printf '%s' "$2"; return; }; shift; done; }
case "${args[0]} ${args[1]}" in
  "api repos/"*/actions/workflows/*/runs\?*) echo '{"workflow_runs":[]}' | emit ;;
  "api repos/"*/actions/runs/*/attempts/*/jobs\?*)
    key=$(sed -E 's#.*/runs/([0-9]+)/attempts/([0-9]+)/jobs.*#\1-\2#' <<<"${args[1]}")
    emit <"$st/jobs-$key.json" ;;
  "api repos/"*/issues\?labels=main-red*)
    if [ -f "$st/open" ]; then jq -n --rawfile t "$st/title" '[{number: 42, title: $t}]'; else echo '[]'; fi | emit ;;
  "api repos/"*/issues/42)
    jq -n --rawfile b "$st/body" '{number: 42, user: {login: "github-actions[bot]"}, body: $b}' | emit ;;
  "api repos/"*/issues/42/comments\?*) emit <"$st/comments.json" ;;
  "issue create")
    [ ! -f "$st/open" ] || { echo "stub gh: second issue for one workflow" >&2; exit 65; }
    opt --title "${args[@]}" >"$st/title"
    opt --body "${args[@]}" >"$st/body"
    echo '[]' >"$st/comments.json"
    touch "$st/open"
    echo create >>"$st/writes" ;;
  "issue comment")
    [ "${args[2]}" = 42 ] || { echo "stub gh: comment on unknown issue" >&2; exit 65; }
    jq --arg b "$(opt --body "${args[@]}")" '. + [{user: {login: "github-actions[bot]"}, body: $b}]' "$st/comments.json" >"$st/c.tmp"
    mv "$st/c.tmp" "$st/comments.json"
    echo comment >>"$st/writes" ;;
  "issue close") rm -f "$st/open"; echo close >>"$st/writes" ;;
  "label create") ;;
  *) echo "stub gh: unexpected call: ${args[*]}" >&2; exit 64 ;;
esac
STUB
chmod +x "$work/bin/gh"
# jobs <run> <attempt> <conclusion of deny>: a CI run's job list.
jobs_fixture() {
  local run="$1" att="$2" deny="$3"
  if [ "$deny" = failure ]; then
    jq -n --arg run "$run" --arg report "$report_job" '{jobs: [
      {name: "Cargo Deny", conclusion: "failure", html_url: "https://github.com/o/r/actions/runs/\($run)/job/1"},
      {name: $report, conclusion: "failure", html_url: "https://github.com/o/r/actions/runs/\($run)/job/2"},
      {name: "Clippy", conclusion: "success", html_url: "https://github.com/o/r/actions/runs/\($run)/job/3"},
      {name: "CI", conclusion: "failure", html_url: "https://github.com/o/r/actions/runs/\($run)/job/4"}]}'
  else
    jq -n --arg run "$run" '{jobs: [
      {name: "Cargo Deny", conclusion: "success", html_url: "https://github.com/o/r/actions/runs/\($run)/job/1"},
      {name: "Cargo Deny advisories ()", conclusion: "skipped", html_url: "https://github.com/o/r/actions/runs/\($run)/job/2"},
      {name: "CI", conclusion: "success", html_url: "https://github.com/o/r/actions/runs/\($run)/job/4"}]}'
  fi >"$st/jobs-$run-$att.json"
}
# alert <run> <number> <attempt> <event> <conclusion>
alert() {
  local env_json
  env_json=$(jq -c .env <<<"$alert_step")
  set +e
  OUT=$(
    while IFS=$'\t' read -r k v; do
      case "$v" in *"\${{"*) ;; *) export "$k=$v" ;; esac
    done < <(jq -r 'to_entries[] | [.key, .value] | @tsv' <<<"$env_json")
    export PATH="$STUB_PATH" GH_STATE="$st" GH_TOKEN=fixture REPO=o/r DEFAULT_BRANCH=main BRANCH=main \
      WORKFLOW_NAME=CI WORKFLOW_ID=7 RUN_ID="$1" RUN_NUMBER="$2" RUN_ATTEMPT="$3" \
      RUN_URL="https://github.com/o/r/actions/runs/$1" RUN_EVENT="$4" CONCLUSION="$5" \
      HEAD_SHA=0123456789abcdef0123456789abcdef01234567 HEAD_MSG="a commit"
    bash -c "$alert_run" 2>&1
  )
  STATUS=$?
  set -e
}
writes() { if [ -f "$st/writes" ]; then paste -sd, - <"$st/writes"; fi; }
jobs_fixture 1001 1 failure
alert 1001 501 1 push failure
expect_status 0
[ "$(writes)" = create ] || fail "a red push must open one issue (writes: $(writes))"
[ "$(cat "$st/title")" = "main is red: CI" ] || fail "issue title: $(cat "$st/title")"
grep -qF "Cargo Deny advisories (RUSTSEC-2026-0543, RUSTSEC-2026-0620)" "$st/body" || fail "issue body lacks the ids: $(cat "$st/body")"
grep -qF -- "- [Cargo Deny](https://github.com/o/r/actions/runs/1001/job/1)" "$st/body" || fail "issue body lacks the deny job"
jobs_fixture 1002 1 failure
alert 1002 502 1 schedule failure
expect_status 0
[ "$(writes)" = create,comment ] || fail "a later red schedule must comment on the same issue (writes: $(writes))"
jq -e '.[-1].body | contains("RUSTSEC-2026-0543") and contains("(schedule, attempt 1)")' "$st/comments.json" >/dev/null ||
  fail "comment lacks the ids: $(cat "$st/comments.json")"
alert 1002 502 1 schedule failure
expect_status 0
expect_out "Issue #42 already has this run -- duplicate delivery."
[ "$(writes)" = create,comment ] || fail "a replayed attempt must not report twice (writes: $(writes))"
jobs_fixture 1003 1 success
alert 1003 503 1 push success
expect_status 0
[ "$(writes)" = create,comment,comment,close ] || fail "a green run must close the issue (writes: $(writes))"
[ ! -f "$st/open" ] || fail "issue still open"
jq -e '.[-1].body | startswith("Green again")' "$st/comments.json" >/dev/null || fail "no recovery comment"
pass

# --- local-pre-push -----------------------------------------------------------------------
CURRENT="local-pre-push"
r="$work/local"
new_repo "$r"
cp "$REPO_ROOT/scripts/check.sh" "$r/scripts/check.sh"
printf '#!/usr/bin/env bash\nexit 0\n' >"$r/scripts/research-env.sh"
chmod +x "$r/scripts/research-env.sh" "$r/scripts/check.sh"
git -C "$r" remote add origin "$work/unreachable-remote"
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$(summary 1)"
local_base=$(commit "$r" "main with an advisory")
git -C "$r" update-ref refs/remotes/origin/main "$local_base"
git -C "$r" checkout -q -b topic
code_change "$r" "local work" >/dev/null
# check <args...>: run check.sh as git runs a pre-push hook (GIT_DIR exported).
check() {
  : >"$STUB_LOG"
  set +e
  OUT=$(cd "$r" && PATH="$STUB_PATH" GIT_DIR="$r/.git" bash scripts/check.sh "$@" 2>&1)
  STATUS=$?
  set -e
}
check origin "$work/unreachable-remote"
expect_status 0
expect_out "cargo deny (bans, licenses, sources)"
expect_out "RUSTSEC-2026-0543 already on main (chrono@0.4.38)"
expect_out "all checks passed"
grep -qF '|check bans licenses sources' "$STUB_LOG" || fail "absolute policy check not run"
! grep -q '^cargo|test' "$STUB_LOG" || fail "the hook must run the fast lane"
expect_clean "$r"
check --fast
expect_status 0
expect_out "already on main"
# A new id fails.
report "$r" 1 <<<"$(adv RUSTSEC-2026-0543 chrono 0.4.38 unmaintained)"$'\n'"$REAL_TIME_0071"$'\n'"$(summary 2)"
commit "$r" "adds time" >/dev/null
check --fast
[ "$STATUS" -ne 0 ] || fail "a new advisory must fail the pre-push check"
expect_out "New advisory finding RUSTSEC-2020-0071 (time@0.1.45)"
expect_no_out "all checks passed"
# A licence failure fails before the advisory comparison, whatever base says.
git -C "$r" reset -q --hard HEAD~1
printf 'error[unlicensed]: ring = 0.16.20 is unlicensed\n' >"$r/.stub/policy.txt"
echo 4 >"$r/.stub/policy.exit"
commit "$r" "adds ring" >/dev/null
check --fast
[ "$STATUS" -ne 0 ] || fail "a licence failure must fail the pre-push check"
expect_out "ring = 0.16.20 is unlicensed"
expect_no_out "all checks passed"
# No local origin/main: a diagnostic, never a silent pass.
git -C "$r" reset -q --hard HEAD~1
git -C "$r" update-ref -d refs/remotes/origin/main
check --fast
[ "$STATUS" -ne 0 ] || fail "a missing origin/main must fail"
expect_out "refs/remotes/origin/main is not available; run: git fetch origin main"
expect_no_out "all checks passed"
expect_clean "$r"
pass

echo "PASS: $count PAN-639 Cargo Deny advisory cases"
