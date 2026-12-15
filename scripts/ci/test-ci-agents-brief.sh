#!/usr/bin/env bash
# PAN-557: AGENTS.md stays the short standing brief. It holds at most 110 lines,
# CLAUDE.md only imports it, and each Key Invariants rule is one line linking
# its full statement in docs/invariants.md (and every statement is linked).
# A rule line is any Markdown list item in that section (`-`, `*`, `+`, `1.` or
# `1)`, then a space or tab). It must end in its one `[IN](docs/invariants.md#iN)`
# link and name docs/invariants.md nowhere else, and no line may continue it,
# indented or not. Only those trailing links are matched against the anchors.
# With a directory argument it checks the copy there and stops. With none it
# checks the repository, then runs each broken copy below and expects a FAIL.
set -euo pipefail
if [ $# -gt 0 ]; then cd "$1"; else cd "$(git rev-parse --show-toplevel)"; fi

lines=$(wc -l < AGENTS.md)
[ "$lines" -le 110 ] || { echo "FAIL: AGENTS.md has $lines lines; the brief limit is 110"; exit 1; }

[ "$(cat CLAUDE.md)" = "@AGENTS.md" ] || { echo "FAIL: CLAUDE.md must contain only @AGENTS.md"; exit 1; }

section=$(awk '/^## Key Invariants/{on=1; next} on && /^## /{exit} on' AGENTS.md)
[ -n "$section" ] || { echo "FAIL: AGENTS.md has no Key Invariants section"; exit 1; }

item='^([-*+]|[0-9]+[.)])[ \t]'
bad=$(awk -v item="$item" '$0 ~ item && !/\[I[0-9]+\]\(docs\/invariants\.md#i[0-9]+\)$/' <<<"$section")
[ -z "$bad" ] || { printf 'FAIL: invariant lines without a trailing docs/invariants.md link:\n%s\n' "$bad"; exit 1; }
multi=$(awk -v item="$item" '$0 ~ item && gsub(/docs\/invariants\.md/, "&") > 1' <<<"$section")
[ -z "$multi" ] || { printf 'FAIL: invariant lines with more than one docs/invariants.md link:\n%s\n' "$multi"; exit 1; }
# Markdown continues a list item on an unindented line too, so every non-blank
# line from a rule line up to the next blank line or rule line counts as
# continuing it. Any indented line in the section counts as well.
cont=$(awk -v item="$item" '/^[ \t]+[^ \t]/ || (in_rule && /[^ \t]/ && $0 !~ item) { print } { in_rule = $0 ~ item || (in_rule && /[^ \t]/) }' <<<"$section")
[ -z "$cont" ] || { printf 'FAIL: an invariant spans more than one line:\n%s\n' "$cont"; exit 1; }

linked=$(awk -v item="$item" '$0 ~ item' <<<"$section" \
  | sed -E 's/^.*\[I([0-9]+)\]\(docs\/invariants\.md#i([0-9]+)\)$/\1 \2/' \
  | awk '$1 != $2 { print "mismatch I" $1 " -> i" $2; next } { print $1 }' | sort -n)
grep -q mismatch <<<"$linked" && { echo "FAIL: link text and anchor differ: $(grep mismatch <<<"$linked")"; exit 1; }
dupes=$(uniq -d <<<"$linked")
[ -z "$dupes" ] || { echo "FAIL: invariants linked twice: $dupes"; exit 1; }
anchors=$(grep -oE '^<a id="i[0-9]+"></a>$' docs/invariants.md | grep -oE '[0-9]+' | sort -n)
[ "$(uniq -d <<<"$anchors")" = "" ] || { echo "FAIL: docs/invariants.md repeats an anchor"; exit 1; }
if ! diff <(echo "$linked") <(echo "$anchors"); then
  echo "FAIL: AGENTS.md links and docs/invariants.md anchors differ"
  exit 1
fi

summary="AGENTS.md brief ($lines lines, $(wc -l <<<"$linked") invariants linked)"
[ $# -eq 0 ] || { echo "PASS: $summary"; exit 0; }

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cases=0
# broken <case> <file> <awk program> <expected FAIL text>: copy the brief, rewrite
# <file> in the copy with the awk program, and require the guard to reject it.
broken() {
  mkdir -p "$scratch/$1/docs"
  cp AGENTS.md CLAUDE.md "$scratch/$1/"
  cp docs/invariants.md "$scratch/$1/docs/"
  awk "$3" "$2" >"$scratch/$1/$2"
  if bash scripts/ci/test-ci-agents-brief.sh "$scratch/$1" >"$scratch/$1.out" 2>&1; then
    cat "$scratch/$1.out"; echo "FAIL: the guard accepted the $1 copy"; exit 1
  fi
  grep -qF -- "$4" "$scratch/$1.out" || { cat "$scratch/$1.out"; echo "FAIL: the $1 copy did not report: $4"; exit 1; }
  cases=$((cases + 1))
}
broken long AGENTS.md '{ print } END { for (i = NR; i < 111; i++) print "" }' \
  'FAIL: AGENTS.md has 111 lines; the brief limit is 110'
broken unlinked AGENTS.md '{ sub(/ \[I45\]\(docs\/invariants\.md#i45\)$/, ""); print }' \
  'FAIL: invariant lines without a trailing docs/invariants.md link:'
broken unanchored docs/invariants.md '!/^<a id="i44"><\/a>$/' \
  'FAIL: AGENTS.md links and docs/invariants.md anchors differ'
broken mislinked AGENTS.md '{ sub(/\[I12\]\(docs\/invariants\.md#i12\)$/, "[I12](docs/invariants.md#i13)"); print }' \
  'FAIL: link text and anchor differ: mismatch I12 -> i13'
broken two-links AGENTS.md '/#i45\)$/ { next } /#i44\)$/ { sub(/$/, " [I45](docs/invariants.md#i45)") } { print }' \
  'FAIL: invariant lines with more than one docs/invariants.md link:'
broken second-mention AGENTS.md '/#i44\)$/ { sub(/ \[I44\]/, " see <./docs/invariants.md#i3> [I44]") } { print }' \
  'FAIL: invariant lines with more than one docs/invariants.md link:'
broken paragraph-link AGENTS.md '/#i45\)$/ { next } /^One line per rule;/ { sub(/$/, " [I45](docs/invariants.md#i45)") } { print }' \
  'FAIL: AGENTS.md links and docs/invariants.md anchors differ'
broken plus-rule AGENTS.md '{ print } /#i45\)$/ { print ""; print "+ A rule with no link." }' \
  'FAIL: invariant lines without a trailing docs/invariants.md link:'
broken numbered-rule AGENTS.md '{ print } /#i45\)$/ { print ""; print "1. A rule with no link." }' \
  'FAIL: invariant lines without a trailing docs/invariants.md link:'
broken indented AGENTS.md '{ print } /#i1\)$/ { print "  and continues here." }' \
  'FAIL: an invariant spans more than one line:'
broken unindented AGENTS.md '{ print } /#i1\)$/ { print "and continues here without indentation." }' \
  'FAIL: an invariant spans more than one line:'

echo "PASS: $summary"
echo "PASS: the guard rejected all $cases broken copies"
