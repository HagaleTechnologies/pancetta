#!/usr/bin/env bash
# PAN-639: Cargo Deny advisory gate.
#
#   deny-advisories.sh --base <commit>   pull request, merge group, local pre-push
#   deny-advisories.sh --absolute        push and schedule on main, manual dispatch
#
# --base scans the current worktree (head) and <commit> (base, in a detached
# temporary worktree) with each tree's own Cargo.toml, Cargo.lock and
# deny.toml, against one RustSec database fetched once. It fails only on a
# finding head has and base does not: an advisory published against a crate
# main already locks is reported as "already on main" and does not block.
# --absolute scans head alone and fails on every finding.
#
# Bans, licenses and sources are NOT checked here; CI and scripts/check.sh run
# them absolutely with `cargo deny check bans licenses sources`.
#
# Findings are keyed by advisory id (one id spanning several crate versions is
# one finding) and yanks by `yanked:<crate>@<version>`. Anything this script
# cannot read as exactly one complete advisory report fails closed: a missing
# base, a failed fetch, an ERROR log, a malformed line, an unexpected error
# diagnostic, a missing or inconsistent summary, or an unexpected exit code.
#
# Exit codes: 0 no blocking finding, 1 blocking finding, 2 usage or tool failure.
#
# The parser below reads cargo-deny 0.22.2's `--format json` stream (JSON Lines
# on stderr). CI pins that version; when it changes, re-read the stream and
# refresh the fixtures in scripts/ci/test-ci-deny-advisories.sh.
set -euo pipefail

usage() {
  echo "usage: $0 --base <commit> | --absolute" >&2
  exit 2
}

die() {
  echo "deny-advisories: $*" >&2
  exit 2
}

mode=""
base_arg=""
while [ $# -gt 0 ]; do
  case "$1" in
    --base)
      if [ $# -lt 2 ] || [ -z "$2" ]; then die "--base needs a commit"; fi
      [ -z "$mode" ] || usage
      mode=compare
      base_arg="$2"
      shift 2
      ;;
    --absolute)
      [ -z "$mode" ] || usage
      mode=absolute
      shift
      ;;
    *) usage ;;
  esac
done
[ -n "$mode" ] || usage

for tool in git jq cargo-deny; do
  command -v "$tool" >/dev/null 2>&1 || die "$tool is required but not on PATH"
done

head_dir=$(git rev-parse --show-toplevel 2>/dev/null) || die "not inside a git worktree"
# annotate <line>: a GitHub Actions workflow command, printed only in Actions.
annotate() {
  if [ "${GITHUB_ACTIONS:-}" = true ]; then
    echo "$1"
  fi
}

tmp=$(mktemp -d "${TMPDIR:-/tmp}/deny-advisories.XXXXXX")
base_dir=""
cleanup() {
  if [ -n "$base_dir" ]; then
    # Best-effort: an interrupted `worktree add` can leave a half-created
    # worktree, and a failure here must not mask the script's exit status.
    git -C "$head_dir" worktree remove --force "$base_dir" >/dev/null 2>&1 || :
    git -C "$head_dir" worktree prune >/dev/null 2>&1 || :
  fi
  rm -rf "$tmp"
}
trap cleanup EXIT
trap 'exit 2' INT TERM HUP

# Normalises one scan into {"problems": [...], "findings": [...]}. A finding is
# {key, packages, message}; problems are reasons the scan cannot be trusted.
# The jq program lives in a quoted heredoc: its $variables would read as shell
# expansions inside single quotes.
parse_jq=$(cat <<'JQ'
def known_codes: ["vulnerability", "unmaintained", "unsound", "notice", "yanked"];
def crate_ok: (.Krate.name | type) == "string" and (.Krate.name | test("^[A-Za-z0-9_-]+$"))
  and (.Krate.version | type) == "string" and (.Krate.version | test("^[0-9A-Za-z.+-]+$"));
def crate: "\(.Krate.name)@\(.Krate.version)";
def msg: (.fields.message // "") | tostring | gsub("[\\r\\n]+"; " ") | .[0:200];
(split("\n") | map(select(test("\\S"))) | map(. as $l | try fromjson catch {"__malformed": $l})) as $recs
| [$recs[] | select(type != "object" or has("__malformed"))] as $bad
| [$recs[] | select(type == "object" and .type == "summary")] as $summaries
| [$recs[] | select(type == "object" and .type == "log"
    and (((.fields.level // "") | tostring | ascii_upcase) == "ERROR"))
  | (.fields.message // "" | tostring | gsub("[\\r\\n]+"; " ") | .[0:400])] as $tool_errors
| [$recs[] | select(type == "object" and .type == "diagnostic" and .fields.severity == "error")] as $errs
| [$errs[] | (.fields.code // "") | tostring | select(. as $c | known_codes | index($c) | not)] as $unexpected
| [$errs[] | select((.fields.code // "") as $c | known_codes | index($c))
    | if .fields.code == "yanked" then
        if ((.fields.graphs // []) | length) >= 1 and ((.fields.graphs[0]) | crate_ok)
        then {key: "yanked:\(.fields.graphs[0] | crate)", package: (.fields.graphs[0] | crate), message: msg}
        else {invalid: "yanked diagnostic without a valid crate name and version"} end
      else
        (.fields.advisory.id) as $id
        | if ($id | type) != "string" or ($id | test("^[A-Za-z][A-Za-z0-9]*-[0-9]{4}-[0-9]+$") | not) then
            {invalid: "\(.fields.code) diagnostic without a valid advisory id"}
          elif ((.fields.graphs // []) | length) == 0 or ([.fields.graphs[] | crate_ok] | all | not) then
            {invalid: "\($id) diagnostic without a valid crate name and version"}
          else
            .fields.graphs[] as $g | {key: $id, package: ($g | crate), message: msg}
          end
      end] as $rows
| ($summaries | if length == 1 then .[0].fields.advisories.errors else null end) as $count
| {
    problems: (
      [$bad[] | "malformed JSON line: \(if type == "object" then .__malformed[0:200] else tostring end)"]
      + [$tool_errors[] | "cargo-deny error: \(.)"]
      + (if ($summaries | length) != 1 then ["expected one advisories summary line, found \($summaries | length)"] else [] end)
      + (if ($summaries | length) == 1 and (($count | type) != "number") then ["summary has no advisories error count"] else [] end)
      + [$unexpected[] | "unexpected error diagnostic code \(.)"]
      + [$rows[] | select(has("invalid")) | .invalid]
      + (if ($count | type) == "number" and $count != ($errs | length)
         then ["summary counts \($count) advisory errors but the report has \($errs | length)"] else [] end)
      + (if $exit == 0 and ($errs | length) > 0 then ["cargo-deny exited 0 with \($errs | length) error diagnostics"]
         elif $exit == 1 and ($errs | length) == 0 then ["cargo-deny exited 1 without an error diagnostic"]
         elif $exit != 0 and $exit != 1 then ["cargo-deny exited \($exit)"]
         else [] end)
    ),
    findings: (
      [$rows[] | select(has("key"))] | group_by(.key)
      | map({key: .[0].key, packages: ([.[].package] | unique | join(", ")), message: .[0].message})
    )
  }
JQ
)

# scan <label> <dir> <offline:true|false>: writes $tmp/<label>.tsv, sorted by
# key: key <TAB> packages <TAB> message. Returns 2 on any untrusted report.
scan() {
  local label="$1" dir="$2" offline="$3" raw="$tmp/$1.jsonl" status=0 parsed problems
  local -a flags=(--locked --log-level warn --all-features --format json)
  [ "$offline" = true ] && flags=(--offline "${flags[@]}")
  (cd "$dir" && cargo-deny "${flags[@]}" --manifest-path ./Cargo.toml check advisories) \
    2>"$raw" >"$tmp/$label.stdout" || status=$?
  if ! parsed=$(jq -Rs --argjson exit "$status" "$parse_jq" "$raw"); then
    echo "deny-advisories: $label scan output could not be read" >&2
    return 2
  fi
  problems=$(jq -r '.problems[]' <<<"$parsed")
  if [ -n "$problems" ]; then
    while IFS= read -r line; do
      echo "deny-advisories: $label scan failed: $line" >&2
      annotate "::error title=Cargo Deny advisories::$label scan failed: $line"
    done <<<"$problems"
    return 2
  fi
  jq -r '.findings[] | [.key, .packages, .message] | @tsv' <<<"$parsed" | LC_ALL=C sort -t "$(printf '\t')" -k1,1 >"$tmp/$label.tsv"
}

# fetch_step <label> <dir> <args...>: an online cargo-deny fetch; fails closed.
fetch_step() {
  local label="$1" dir="$2"
  shift 2
  if ! (cd "$dir" && cargo-deny "$@") >"$tmp/fetch-$label.log" 2>&1; then
    echo "deny-advisories: cargo-deny $* failed in the $label tree:" >&2
    sed 's/^/  /' "$tmp/fetch-$label.log" >&2
    annotate "::error title=Cargo Deny advisories::cargo-deny $* failed in the $label tree"
    return 2
  fi
}

if [ "$mode" = absolute ]; then
  scan head "$head_dir" false || exit 2
  total=$(wc -l <"$tmp/head.tsv" | tr -d ' ')
  if [ "$total" -eq 0 ]; then
    echo "Cargo Deny advisories ok: no finding at $(git -C "$head_dir" rev-parse --short HEAD) (absolute)."
    exit 0
  fi
  while IFS=$'\t' read -r key packages message; do
    echo "Advisory finding $key ($packages): $message"
    annotate "::error title=Cargo Deny advisory $key::$key ($packages): $message"
  done <"$tmp/head.tsv"
  # sed, not grep: zero RustSec ids (every finding is a yank) must not fail
  # the pipeline, and the [ -n "$ids" ] guard below carries the empty case.
  ids=$(cut -f1 "$tmp/head.tsv" | sed -n '/^RUSTSEC-[0-9]\{4\}-[0-9]\{1,\}$/p' | LC_ALL=C sort -u | paste -sd, - | sed 's/,/, /g')
  if [ -n "${GITHUB_OUTPUT:-}" ] && [ -n "$ids" ]; then
    echo "ids=$ids" >>"$GITHUB_OUTPUT"
  fi
  echo "Cargo Deny advisories FAILED: $total finding(s) (absolute mode fails on every finding)." >&2
  exit 1
fi

# --- comparison mode ---------------------------------------------------------
base_commit=$(git -C "$head_dir" rev-parse --verify --quiet "${base_arg}^{commit}") ||
  die "base commit '$base_arg' is not available in this clone (fetch it, e.g. \`git fetch origin main\`)"
base_dir="$tmp/base"
git -C "$head_dir" worktree add --detach --quiet "$base_dir" "$base_commit" >"$tmp/worktree.log" 2>&1 || {
  base_dir=""
  sed 's/^/  /' "$tmp/worktree.log" >&2
  die "could not check out base commit $base_commit"
}

fetch_step head "$head_dir" fetch db || exit 2
fetch_step head "$head_dir" --locked --all-features fetch index || exit 2
fetch_step base "$base_dir" --locked --all-features fetch index || exit 2
scan head "$head_dir" true || exit 2
scan base "$base_dir" true || exit 2

short_base=$(git -C "$head_dir" rev-parse --short "$base_commit")
# Key lists as files, not associative arrays: macOS ships Bash 3.2, and the
# pre-push hook runs this script there.
cut -f1 "$tmp/base.tsv" >"$tmp/base.keys"
cut -f1 "$tmp/head.tsv" >"$tmp/head.keys"
new=0
shared=0
while IFS=$'\t' read -r key packages message; do
  if grep -qxF -- "$key" "$tmp/base.keys"; then
    echo "$key already on main ($packages): $message"
    shared=$((shared + 1))
  else
    echo "New advisory finding $key ($packages): $message"
    annotate "::error title=New Cargo Deny advisory $key::$key ($packages) is not on base $short_base: $message"
    new=$((new + 1))
  fi
done <"$tmp/head.tsv"
while IFS=$'\t' read -r key packages _; do
  if ! grep -qxF -- "$key" "$tmp/head.keys"; then
    echo "$key no longer present ($packages was on base $short_base)"
  fi
done <"$tmp/base.tsv"

if [ "$new" -gt 0 ]; then
  echo "Cargo Deny advisories FAILED: $new new finding(s) relative to base $short_base; $shared already on main." >&2
  exit 1
fi
echo "Cargo Deny advisories ok: no new finding relative to base $short_base ($shared already on main)."
