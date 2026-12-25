#!/usr/bin/env bash
# PAN-515: the on-demand macOS full-suite workflow links and runs the whole test
# suite on a GitHub-hosted Mac, starts only on dispatch or on a working-branch
# push that edits it, and publishes its result even when the suite fails.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
ruby -ryaml <<'RUBY'
path = '.github/workflows/macos-suite.yml'
wf = YAML.load_file(path)
# Psych reads the bare `on:` key as boolean true (YAML 1.1).
on = wf['on'] || wf[true] || raise('no triggers')
raise 'triggers must be workflow_dispatch and push only' unless on.keys.sort == %w[push workflow_dispatch]
push = on.fetch('push') || raise('push trigger has no filters')
raise 'push must run only when this workflow changes' unless push['paths'] == [path]
ignored = push['branches-ignore'] || raise('push must ignore main')
raise 'push must ignore main' unless ignored.include?('main')
raise 'push must ignore the merge queue' unless ignored.include?('gh-readonly-queue/**')
raise 'push must ignore Dependabot' unless ignored.include?('dependabot/**')
raise 'push must not name branches' if push.key?('branches')
raise 'token must be contents: read' unless wf['permissions'] == { 'contents' => 'read' }
jobs = wf.fetch('jobs')
raise 'expected one job' unless jobs.size == 1
job = jobs.values.first
raise 'job must run on macos-latest' unless job['runs-on'] == 'macos-latest'
steps = job.fetch('steps')
build = steps.find { |s| s['id'] == 'build' } || raise('no build step')
raise 'build step must compile the suite' unless build['run'] == 'cargo test --workspace --exclude pancetta-research --features transmit --no-run'
suite = steps.find { |s| s['run'].to_s.start_with?('cargo test --workspace --exclude pancetta-research --features transmit --no-fail-fast') }
raise 'no suite step' unless suite
gate = "always() && steps.build.outcome == 'success'"
report = steps.find { |s| s['name'] == 'Report suite results' } || raise('no result step')
raise 'result step must run after a failing suite' unless report['if'] == gate
raise 'result step must publish totals' unless report['run'].include?('title=macOS suite totals')
raise 'result step must count test targets that crash' unless report['run'].include?('to rerun pass')
tls = steps.find { |s| s['run'].to_s.include?('--lib tls_untrusted -- --nocapture --test-threads=1') }
raise 'no TLS capture step' unless tls
raise 'TLS capture step must run after a failing suite' unless tls['if'] == gate
puts 'PASS: on-demand macOS full suite (PAN-515)'
RUBY
