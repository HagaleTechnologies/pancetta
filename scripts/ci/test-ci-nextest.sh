#!/usr/bin/env bash
# Offline guard for PAN-314's coverage, gating and retry policy.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
ruby -ryaml -ropen3 <<'RUBY'
jobs = YAML.load_file('.github/workflows/ci.yml').fetch('jobs')
check = jobs.fetch('workspace-check')
tests = jobs.fetch('workspace-tests')
raise 'matrix' unless tests.fetch('strategy') == {'fail-fast' => false, 'matrix' => {'partition' => [1, 2, 3, 4]}}
raise 'name' unless tests['name'] == 'Workspace Tests (${{ matrix.partition }}/4)'
# PAN-615: the test-harness TX-worker integration job is the third heavy lane.
tx = jobs.fetch('workspace-tx-integration')
raise 'tx name' unless tx['name'] == 'Workspace TX Integration'
[tests, tx].each do |lane|
  %w[needs if runs-on env].each { |key| raise "#{lane['name']} #{key}" unless lane[key] == check[key] }
end
raise 'always' unless tests.fetch('if').start_with?('always() &&')
steps = tests.fetch('steps')
check_steps = check.fetch('steps')
tx_steps = tx.fetch('steps')
# These steps must retain identical setup and explicit admission failure behavior.
check_steps.take(5).each_with_index do |step, i|
  raise "setup #{i}" unless steps[i] == step
  raise "tx setup #{i}" unless tx_steps[i] == step
end
toolchain = ->(ss) { ss.find { |s| s['uses'].to_s.start_with?('dtolnay/rust-toolchain@') } }
raise 'toolchain' unless toolchain.call(steps) == toolchain.call(check_steps)
raise 'tx toolchain' unless toolchain.call(tx_steps) == toolchain.call(check_steps)
cache = steps.find { |s| s['uses'].to_s.start_with?('Swatinem/rust-cache@') }
raise 'cache' unless cache.fetch('with').fetch('key') == 'workspace-tests-ubuntu-24.04'
install = steps.find { |s| s['name'] == 'Install nextest' }.fetch('run')
raise 'pinned prebuilt' unless install.include?('cargo-nextest-0.9.151-x86_64-unknown-linux-gnu.tar.gz') && install.include?('cargo nextest --version')
base = 'cargo nextest run --profile ci --workspace --exclude pancetta-research --features transmit'
build = steps.find { |s| s['name'] == 'Build workspace tests' }
run = steps.find { |s| s['name'] == 'Test workspace partition' }
raise 'compile' unless build['run'] == "#{base} --no-run"
raise 'partition' unless run['run'] == "#{base} --partition count:${{ matrix.partition }}/4 --no-fail-fast"
raise 'build order' unless steps.index(build) < steps.index(run)
raise 'continue-on-error' if tests['continue-on-error'] || steps.any? { |s| s['continue-on-error'] }
commands = check_steps.map { |s| s['run'] }.compact
# PAN-321 removed the workspace and station no-default checks as redundant.
[
  'cargo check -p pancetta-ft8 --no-default-features',
  'cargo build --workspace --exclude pancetta-research --examples',
  'cargo test --doc --workspace --exclude pancetta-research --features transmit'
].each { |cmd| raise cmd unless commands.include?(cmd) }
# PAN-615: the two test-harness targets (skipped by --all-targets) run, by
# their original step names, in the TX integration job, after its cache step.
tx_cache = tx_steps.index { |s| s['uses'].to_s.start_with?('Swatinem/rust-cache@') }
raise 'tx cache' unless tx_steps[tx_cache].fetch('with').fetch('key') == 'workspace-tx-integration-ubuntu-24.04'
{
  'Real TX worker integration tests' => 'cargo test -p pancetta --features test-harness --test coord_sim --test tx_ptt_integration',
  'Real TX worker integration clippy' => 'cargo clippy -p pancetta --features test-harness --test coord_sim --test tx_ptt_integration'
}.each do |name, cmd|
  i = tx_steps.index { |s| s['name'] == name && s['run'] == cmd }
  raise "tx step: #{name}" unless i && i > tx_cache && !tx_steps[i].key?('if') && !tx_steps[i].key?('env')
  raise "#{name} still in workspace-check" if commands.include?(cmd)
end
raise 'tx continue-on-error' if tx['continue-on-error'] || tx_steps.any? { |s| s['continue-on-error'] }
# PAN-513: the default-feature FT8 lane runs through the same ci profile and
# nextest pin as workspace-tests, so the overrides isolate its wall-clock
# decode tests too; nextest runs no doctests, so they keep a cargo step.
standalone = 'cargo nextest run --profile ci -p pancetta-ft8 --no-fail-fast'
standalone_doc = 'cargo test -p pancetta-ft8 --doc'
raise 'standalone' unless commands.include?(standalone) && commands.include?(standalone_doc)
raise 'standalone libtest run' if commands.include?('cargo test -p pancetta-ft8')
standalone_step = check_steps.find { |s| s['run'] == standalone }
raise 'standalone step name' unless standalone_step['name'] == 'Run FT8 tests (default features, the standalone build)'
check_install = check_steps.find { |s| s['name'] == 'Install nextest' }
raise 'standalone nextest pin' unless check_install && check_install['run'] == install
raise 'standalone nextest order' unless check_steps.index(check_install) < check_steps.index(standalone_step)
# PAN-543: both lanes must check the reference FFT backend before replay.
[run, standalone_step].each do |step|
  raise "AVX replay #{step['name']}" unless step.dig('env', 'PANCETTA_REQUIRE_DISPENSA_AVX') == '1'
end
# PAN-531: the listed SNRs hold on glibc 2.39's libm, so both replay lanes
# stay on the Ubuntu 24.04 image and its own rust-cache generation.
raise 'reference image' unless check['runs-on'] == 'ubuntu-24.04'
check_cache = check_steps.find { |s| s['uses'].to_s.start_with?('Swatinem/rust-cache@') }
raise 'check cache' unless check_cache.fetch('with').fetch('key') == 'workspace-check-ubuntu-24.04'
raise 'old workspace run' if commands.include?('cargo test --workspace --exclude pancetta-research --features transmit')
filters = jobs['changes']['steps'].find { |s| s['id'] == 'filter' }['with']['filters']
code_paths = YAML.safe_load(filters).fetch('code')
conformance_paths = %w[
  .config/nextest.toml
  pancetta-ft8/tests/fixtures/dispensa/ftx-cycle.vectors.v1.json
  pancetta-ft8/tests/fixtures/wav/wsjt/181201_180245.wav
  pancetta-ft8/tests/fixtures/wav/wsjt/210703_133430.wav
  pancetta-ft8/tests/fixtures/wav/jtdx/190227_155815.wav
  pancetta-ft8/tests/fixtures/wav/generated/ft8_cq.wav
  docs/decoder-crate.md
]
conformance_paths.each { |path| raise "paths #{path}" unless code_paths.include?(path) }
ci = jobs.fetch('ci')
%w[workspace-check workspace-tests workspace-tx-integration].each { |lane| raise lane unless ci['needs'].include?(lane) }
raise 'aggregator always' unless ci['if'] == 'always()'
[steps, tx_steps].each do |lane_steps|
  failure = lane_steps.first.fetch('run')
  %w[success skipped failure cancelled].each do |result|
    _, _, status = Open3.capture3('bash', '-c', failure.gsub('${{ needs.codex-clean.result }}', result))
    raise "admission #{result}" unless status.success? == %w[success skipped].include?(result)
  end
end
aggregate = ci.fetch('steps').first.fetch('run')
[
  [%w[success success], true], [%w[success skipped], true],
  [%w[success failure], false], [%w[success cancelled], false]
].each do |results, expected|
  require 'json'
  _, _, status = Open3.capture3('bash', '-c', aggregate.gsub('${{ toJSON(needs.*.result) }}', results.to_json))
  raise "aggregate #{results}" unless status.success? == expected
end
puts 'PASS: nextest workflow coverage and gating'
RUBY
python3 <<'PY'
import tomllib
with open(".config/nextest.toml", "rb") as f:
    config = tomllib.load(f)
ci = config["profile"]["ci"]
assert ci["retries"] == 0 and ci["flaky-result"] == "pass"
assert config["test-groups"] == {
    "real-time-budget": {"max-threads": 1},
    "hamlib": {"max-threads": 1},
}
assert ci["overrides"] == [
    {
        "filter": "package(=pancetta-ft8) & binary(=wav_decode_tests) & test(=test_decode_within_realtime_budget)",
        "test-group": "real-time-budget",
        "retries": 1,
    },
    {
        "filter": "package(=pancetta-ft8) & (binary(=pan318_overlap_tests) | binary(=subtraction_recall_superset) | (binary(=encode_split_test) & test(=station_max_preset_decodes_like_the_station)))",
        "threads-required": "num-cpus",
        "retries": 1,
    },
    {
        "filter": "package(=pancetta) & binary(=tui_lifecycle) & test(=pan333_normal_quit_restores_terminal_and_exits_zero)",
        "threads-required": "num-cpus",
        "retries": 1,
    },
    {"filter": "package(=pancetta-hamlib)", "test-group": "hamlib"},
]
assert set(config["profile"]) == {"ci"}, "leave default/local retry behavior unchanged"
print("PASS: scoped nextest retry policy")
PY
