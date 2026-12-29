#!/usr/bin/env bash
# PAN-626: the workspace denies dead_code and unused_imports, every member
# except pancetta-research inherits that table, no source file re-allows either
# lint for a whole crate or module, and pancetta-research restates only the
# workspace clippy table so it stays outside the deny.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# 1. The lint table, member inheritance and no crate- or module-wide allow.
python3 - <<'PY'
import pathlib
import re
import sys
import tomllib

# Crate roots whose `#![allow(dead_code, unused_imports)]` the PAN-626
# follow-up still has to remove (pancetta-tui, then the pancetta library and
# binary). This list only shrinks: an entry whose allow is gone fails below,
# so whoever removes an allow also removes its entry.
PENDING = {
    "pancetta-tui/src/lib.rs",
    "pancetta/src/lib.rs",
    "pancetta/src/main.rs",
}

root = tomllib.loads(pathlib.Path("Cargo.toml").read_text(encoding="utf-8"))
workspace = root["workspace"]
lints = workspace.get("lints", {})
rust = lints.get("rust", {})
for name in ("dead_code", "unused_imports"):
    level = rust.get(name)
    if isinstance(level, dict):
        level = level.get("level")
    if level != "deny":
        sys.exit(f'Cargo.toml [workspace.lints.rust] must set {name} = "deny" (PAN-626), found {level!r}')

members = workspace["members"]
for member in members:
    manifest = tomllib.loads(pathlib.Path(member, "Cargo.toml").read_text(encoding="utf-8"))
    table = manifest.get("lints", {})
    if member == "pancetta-research":
        if table.get("workspace"):
            sys.exit("pancetta-research must not inherit [workspace.lints]: it stays outside the PAN-626 deny")
        if set(table) != {"clippy"} or table["clippy"] != lints.get("clippy"):
            sys.exit("pancetta-research [lints] must hold exactly a copy of [workspace.lints.clippy]")
        continue
    if table != {"workspace": True}:
        sys.exit(f"{member}/Cargo.toml must declare exactly [lints] workspace = true (PAN-626), found {table!r}")

inner = re.compile(r"#!\[[^\]]*?\b(?:allow|expect)\s*\(([^)]*)\)")
named = re.compile(r"\b(dead_code|unused_imports|unused|warnings)\b")
hits = []
pending_seen = set()
for member in members:
    if member == "pancetta-research":
        continue
    for path in sorted(pathlib.Path(member).rglob("*.rs")):
        if "target" in path.parts or "vendor" in path.parts:
            continue
        text = path.read_text(encoding="utf-8", errors="replace")
        for match in inner.finditer(text):
            if named.search(match.group(1)):
                if path.as_posix() in PENDING:
                    pending_seen.add(path.as_posix())
                    continue
                line = text.count("\n", 0, match.start()) + 1
                hits.append(f"{path}:{line}: {text.splitlines()[line - 1].strip()}")
if hits:
    sys.exit(
        "crate- or module-wide allow of dead_code or unused_imports (PAN-626); "
        "delete the item, gate it with #[cfg(test)], or put an item-level allow "
        "with a // rationale: line on it:\n" + "\n".join(hits)
    )
stale = sorted(PENDING - pending_seen)
if stale:
    sys.exit(
        "PENDING lists a crate root that no longer allows dead_code or "
        "unused_imports; remove it from scripts/ci/test-ci-dead-code-lints.sh:\n"
        + "\n".join(stale)
    )
PY

# 2. The table makes cargo fail a member that adds an unused function or import,
#    and the error names it. A scratch workspace keeps this offline and fast.
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
mkdir -p "$scratch/probe/src"
{
  printf '[workspace]\nmembers = ["probe"]\nresolver = "2"\n\n[workspace.lints.rust]\n'
  python3 - <<'PY'
import pathlib
import tomllib

rust = tomllib.loads(pathlib.Path("Cargo.toml").read_text(encoding="utf-8"))["workspace"]["lints"]["rust"]
for name, level in rust.items():
    print(f'{name} = "{level}"' if isinstance(level, str) else f"{name} = {level!r}")
PY
} >"$scratch/Cargo.toml"
printf '[package]\nname = "probe"\nversion = "0.1.0"\nedition = "2021"\n\n[lints]\nworkspace = true\n' >"$scratch/probe/Cargo.toml"
printf 'use std::collections::HashMap;\nfn pan626_unused_probe() {}\n' >"$scratch/probe/src/lib.rs"
set +e
out=$(cd "$scratch" && CARGO_TARGET_DIR="$scratch/target" cargo check --offline --quiet 2>&1)
status=$?
set -e
if [ "$status" -eq 0 ]; then
  echo "FAIL: a member with an unused function and import compiled under [workspace.lints.rust]"
  exit 1
fi
grep -qF "function \`pan626_unused_probe\` is never used" <<<"$out" || { echo "FAIL: the error does not name the unused function:"; echo "$out"; exit 1; }
grep -qF "unused import: \`std::collections::HashMap\`" <<<"$out" || { echo "FAIL: the error does not name the unused import:"; echo "$out"; exit 1; }

echo 'PASS: dead_code and unused_imports are denied workspace-wide with no crate-wide allow (PAN-626)'
