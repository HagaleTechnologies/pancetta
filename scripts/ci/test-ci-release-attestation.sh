#!/usr/bin/env bash
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
ruby -ryaml -e '
steps = YAML.load_file(".github/workflows/release.yml").fetch("jobs").fetch("release").fetch("steps")
step = steps.find { |s| s["name"] == "Generate aggregate SHA256SUMS" } || raise("Missing checksum step")
raise "Manifest ordering" unless steps.index(step) > steps.index { |s| s.fetch("uses", "").start_with?("actions/download-artifact@") } && steps.index(step) < steps.index { |s| s["name"] == "Create draft release (operator publishes)" }
File.write(ARGV[0], step.fetch("run"))
' "$work/manifest.sh"
mkdir "$work/dist"
printf linux > "$work/dist/pancetta-v1.2.3-x86_64-unknown-linux-gnu.tar.gz"
printf windows > "$work/dist/pancetta-v1.2.3-x86_64-pc-windows-gnu.zip"
for decoy in pancetta-v1.2.3.zip.sha256 pancetta-v1.2.3-linux.debug pancetta-v1.2.3-mac.dSYM.tar.gz; do
  printf decoy > "$work/dist/$decoy"
done
(cd "$work" && bash manifest.sh)
test "$(wc -l < "$work/dist/SHA256SUMS")" -eq 2
test "$(grep -Ec '^[0-9a-f]{64}  pancetta-[^/ ]+\.(tar.gz|zip)$' "$work/dist/SHA256SUMS")" -eq 2
if grep -Eq '\.sha256|\.debug|\.dSYM' "$work/dist/SHA256SUMS"; then echo 'Unexpected content' >&2; exit 1; fi
LC_ALL=C sort -k2 "$work/dist/SHA256SUMS" > "$work/sorted"
cmp "$work/sorted" "$work/dist/SHA256SUMS"
(cd "$work/dist" && sha256sum -c SHA256SUMS)
rm "$work/dist/pancetta-v1.2.3-x86_64-pc-windows-gnu.zip"
(cd "$work/dist" && sha256sum -c --ignore-missing SHA256SUMS)
echo 'PASS: sorted archive-only manifest, self-verification and partial downloads'
ruby -ryaml <<'RUBY'
raw = File.read('.github/workflows/release.yml')
jobs = YAML.load(raw).fetch('jobs')
build = jobs.fetch('build')
raise 'Wrong build permissions' unless build['permissions'] == {'contents' => 'read', 'id-token' => 'write', 'attestations' => 'write'}
steps = build.fetch('steps')
attest = steps.find { |s| s.fetch('uses', '').start_with?('actions/attest-build-provenance@') } || raise('Missing attestation')
raise 'Unpinned attestation' unless raw.match?(/uses: actions\/attest-build-provenance@[0-9a-f]{40} # v4\.2\.2/)
raise 'Wrong tag guard' unless attest['if'] == "startsWith(github.ref, 'refs/tags/v')"
['pancetta-*.tar.gz', 'pancetta-*.zip'].each do |glob|
  raise "Missing subject #{glob}" unless attest.fetch('with').fetch('subject-path').lines.map(&:strip).include?(glob)
end
package = steps.index { |s| s['name'] == 'Package' }
upload = steps.index { |s| s.fetch('uses', '').start_with?('actions/upload-artifact@') }
raise 'Wrong attestation order' unless package < steps.index(attest) && steps.index(attest) < upload
puts 'PASS: SHA-pinned, tag-gated per-leg attestation and least-privilege scopes'
RUBY
grep -qF 'sha256sum -c --ignore-missing SHA256SUMS' docs/UPGRADING.md
grep -qF 'shasum -a 256 -c --ignore-missing SHA256SUMS' docs/UPGRADING.md
grep -qE 'gh attestation verify .* --repo HagaleTechnologies/pancetta' docs/UPGRADING.md
for glob in '*.debug' '*.dSYM.tar.gz'; do grep -qF "$glob" docs/UPGRADING.md; done
head -n 25 .github/workflows/release.yml | grep -qF 'id-token/attestations write'
ruby <<'RUBY'
section = File.read('docs/DECISIONS/config-and-platform.md').split(/^## /).find { |s| s.start_with?('Release build provenance and pre-release marking (PAN-308,') }
raise 'Missing PAN-308 decision' unless section
['id-token: write', 'attestations: write', 'PAN-106'].each { |text| raise "Missing #{text}" unless section.include?(text) }
RUBY
echo 'PASS: operator verification commands, symbol assets and PAN-106 scope decision documented'
# PAN-616: Cargo Deny evaluates exactly the targets the release matrix ships,
# so a crate pulled in only for one shipped platform cannot skip its licence,
# ban, source and advisory checks. Any other matrix or policy shape fails.
release_targets() {
  ruby -ryaml -rjson -e '
matrix = YAML.load_file(ARGV[0]).fetch("jobs").fetch("build").fetch("strategy").fetch("matrix")
raise "Unsupported release matrix: expected only an include list, got #{matrix.inspect}" unless matrix.is_a?(Hash) && matrix.keys == ["include"]
entries = matrix["include"]
raise "Release matrix include must be a non-empty list" unless entries.is_a?(Array) && !entries.empty?
targets = entries.map do |entry|
  target = entry.is_a?(Hash) ? entry["target"] : nil
  raise "Release matrix entry without a target: #{entry.inspect}" unless target.is_a?(String) && !target.empty?
  target
end
puts JSON.generate(targets)
' "$1"
}
compare_targets() {
  local release
  release=$(release_targets "$1") || return 1
  python3 - "$release" "$1" "$2" <<'PY'
import json, sys, tomllib
release, release_path, deny_path = json.loads(sys.argv[1]), sys.argv[2], sys.argv[3]
with open(deny_path, 'rb') as f:
    policy = tomllib.load(f).get('graph', {}).get('targets')
if not isinstance(policy, list) or not policy or not all(isinstance(t, str) and t for t in policy):
    sys.exit(f'Unsupported {deny_path} [graph].targets: expected a non-empty list of target triples, got {policy!r}')
missing = sorted(set(release) - set(policy))
extra = sorted(set(policy) - set(release))
for target in missing:
    print(f'FAIL: {release_path} builds {target}, but {deny_path} [graph].targets does not list it', file=sys.stderr)
for target in extra:
    print(f'FAIL: {deny_path} [graph].targets lists {target}, which {release_path} does not build', file=sys.stderr)
sys.exit(1 if missing or extra else 0)
PY
}
compare_targets .github/workflows/release.yml deny.toml
ruby -ryaml -e '
added = YAML.load_file(".github/workflows/release.yml")
added.fetch("jobs").fetch("build").fetch("strategy").fetch("matrix").fetch("include") << {"target" => "riscv64gc-unknown-linux-gnu", "os" => "ubuntu-latest"}
File.write(ARGV[0], YAML.dump(added))
empty = YAML.load_file(".github/workflows/release.yml")
empty.fetch("jobs").fetch("build").fetch("strategy").fetch("matrix")["include"] = []
File.write(ARGV[1], YAML.dump(empty))
' "$work/release-added.yml" "$work/release-empty.yml"
python3 - "$work/deny-added.toml" <<'PY'
import sys, tomllib
with open('deny.toml', encoding='utf-8') as f:
    text = f.read()
mutated = text.replace('targets = [\n', 'targets = [\n    "x86_64-pc-windows-msvc",\n', 1)
assert 'x86_64-pc-windows-msvc' in tomllib.loads(mutated)['graph']['targets']
with open(sys.argv[1], 'w', encoding='utf-8') as f:
    f.write(mutated)
PY
expect_target_failure() {
  if compare_targets "$1" "$2" 2> "$work/compare.err"; then
    echo "Accepted mismatched targets: $1 vs $2" >&2
    exit 1
  fi
  grep -qF "$3" "$work/compare.err" || { cat "$work/compare.err" >&2; exit 1; }
}
expect_target_failure "$work/release-added.yml" deny.toml 'builds riscv64gc-unknown-linux-gnu'
expect_target_failure .github/workflows/release.yml "$work/deny-added.toml" 'lists x86_64-pc-windows-msvc'
expect_target_failure "$work/release-empty.yml" deny.toml 'must be a non-empty list'
echo 'PASS: deny.toml [graph].targets match the release matrix; a target added on either side fails by name'
