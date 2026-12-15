#!/usr/bin/env bash
# PAN-557: AGENTS.md stays the short standing brief. It holds at most 110 lines,
# CLAUDE.md only imports it, and each Key Invariants rule is one line linking
# its full statement in docs/invariants.md (and every statement is linked).
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

lines=$(wc -l < AGENTS.md)
[ "$lines" -le 110 ] || { echo "FAIL: AGENTS.md has $lines lines; the brief limit is 110"; exit 1; }

[ "$(cat CLAUDE.md)" = "@AGENTS.md" ] || { echo "FAIL: CLAUDE.md must contain only @AGENTS.md"; exit 1; }

section=$(awk '/^## Key Invariants/{on=1; next} on && /^## /{exit} on' AGENTS.md)
[ -n "$section" ] || { echo "FAIL: AGENTS.md has no Key Invariants section"; exit 1; }

bad=$(grep -E '^[-*] ' <<<"$section" | grep -vE '\[I[0-9]+\]\(docs/invariants\.md#i[0-9]+\)$' || true)
[ -z "$bad" ] || { printf 'FAIL: invariant lines without a trailing docs/invariants.md link:\n%s\n' "$bad"; exit 1; }
cont=$(grep -E '^[[:space:]]+[^[:space:]]' <<<"$section" || true)
[ -z "$cont" ] || { printf 'FAIL: an invariant spans more than one line:\n%s\n' "$cont"; exit 1; }

linked=$(grep -oE '\[I[0-9]+\]\(docs/invariants\.md#i[0-9]+\)' <<<"$section" \
  | sed -E 's/^\[I([0-9]+)\]\(docs\/invariants\.md#i([0-9]+)\)$/\1 \2/' \
  | awk '$1 != $2 { print "mismatch I" $1 " -> i" $2; next } { print $1 }' | sort -n)
grep -q mismatch <<<"$linked" && { echo "FAIL: link text and anchor differ: $(grep mismatch <<<"$linked")"; exit 1; }
dupes=$(uniq -d <<<"$linked")
[ -z "$dupes" ] || { echo "FAIL: invariants linked twice: $dupes"; exit 1; }
anchors=$(grep -oE '^<a id="i[0-9]+"></a>$' docs/invariants.md | grep -oE '[0-9]+' | sort -n)
[ "$(uniq -d <<<"$anchors")" = "" ] || { echo "FAIL: docs/invariants.md repeats an anchor"; exit 1; }
[ "$linked" = "$anchors" ] || {
  echo "FAIL: AGENTS.md links and docs/invariants.md anchors differ"
  diff <(echo "$linked") <(echo "$anchors") || true
  exit 1
}

echo "PASS: AGENTS.md brief ($lines lines, $(wc -l <<<"$linked") invariants linked)"
