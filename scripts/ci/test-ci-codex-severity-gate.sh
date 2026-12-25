#!/usr/bin/env bash
# PAN-637: the Codex gate keeps P0 and P1 findings open until a person resolves
# them. An unresolved Codex thread whose first comment reads "P0 Badge", "P1 Badge"
# or no readable "P<n> Badge" fails the round and is never auto-resolved; P2 and P3
# threads keep the PAN-254 behaviour. Runs the real compute-verdict step body from
# wait-for-codex.yml against a stateful mock gh. Keep this file ASCII: an unset
# locale makes Ruby reject non-ASCII text in the heredoc.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
ruby -ryaml -rjson -rtmpdir -rfileutils -ropen3 <<'RUBY'
steps = YAML.load_file('.github/workflows/wait-for-codex.yml')
  .fetch('jobs').fetch('codex-review-response').fetch('steps')
step = steps.find { |s| s['id'] == 'compute-verdict' } or raise 'missing step compute-verdict'
h1 = 'a' * 40
finding = 'c' * 40
since = '2026-11-01T11:00:00Z'
codex = 'chatgpt-codex-connector'
template = step.fetch('run')
exprs = {'baseline_pure' => nil, 'baseline_initiated' => nil}
exprs.each_key do |name|
  expr = "'${{ steps.baseline.outputs.#{name} }}'"
  raise "missing #{expr}" unless template.include?(expr)
end
# The baseline step's own rules: unresolved threads whose first comment predates
# the request; "pure" also needs every comment by Codex or this workflow, and
# "initiated" needs Codex to have started the thread.
body_for = lambda do |threads|
  open = threads.reject { |t| t['resolved'] }.select { |t| t['comments'][0]['createdAt'] < since }
  pure = open.select { |t| t['comments'].all? { |c| [codex, 'github-actions'].include?(c['author']['login']) } }
  initiated = open.select { |t| t['comments'][0]['author']['login'] == codex }
  values = {'baseline_pure' => pure.map { |t| t['id'] }, 'baseline_initiated' => initiated.map { |t| t['id'] }}
  body = values.reduce(template) do |acc, (name, ids)|
    acc.sub("'${{ steps.baseline.outputs.#{name} }}'", "'#{JSON.generate(ids)}'")
  end
  raise 'unresolved expression' if body.include?('${{')
  body
end

# Every gh call goes through this stateful mock and is logged in order. The
# thread page returns each thread's first-comment body only when the query asks
# for it with the exact field the gate reads, so a dropped field fails the P2
# cases. Unexpected calls are persisted as failures even where the workflow
# ignores a command's exit code.
mock = <<~'MOCK'
  #!/usr/bin/env ruby
  require 'json'
  file = ENV.fetch('MOCK_STATE')
  s = JSON.parse(File.read(file))
  args = ARGV
  out = nil
  code = 0
  label = "codex-clean:#{s['h1'][0, 12]}"
  first_comment = 'firstComment: comments(first: 1) { nodes { body } }'
  log = ->(kind, extra = {}) { s['log'] << {'kind' => kind}.merge(extra) }
  unexpected = lambda do |why|
    s['unexpected'] << {'why' => why, 'args' => args}
    code = 99
  end
  graphql = args.length >= 4 && args[0..2] == ['api', 'graphql', '-f'] && args[3].start_with?('query=')
  if args.length == 9 && args[0..2] == ['label', 'create', label] && args[3] == '--color' &&
     args[5] == '--description' && args[7..8] == ['--repo', 'test/repo']
    log.call('label-create')
  elsif args == ['api', '--paginate', 'repos/test/repo/issues/17/comments?per_page=100']
    log.call('comments')
    out = JSON.generate([{'body' => "<!-- codex-review-request head_sha=#{s['h1']} -->",
                          'user' => {'login' => 'trusted'}}])
  elsif args == ['api', '-X', 'POST', 'repos/test/repo/issues/17/labels', '-f', "labels[]=#{label}"]
    log.call('labels-post')
  elsif args == ['api', 'repos/test/repo/pulls/17', '--jq', '.head.sha']
    log.call('pulls')
    out = s['h1']
  elsif args.length == 2 && args[0] == 'api' && args[1].start_with?('repos/test/repo/compare/')
    log.call('compare', 'range' => args[1].delete_prefix('repos/test/repo/compare/'))
    out = JSON.generate('merge_base_commit' => {'sha' => s['finding']},
                        'files' => s['touched'].map { |path| {'filename' => path} })
  elsif graphql && args[3].include?('reviewThreads(first: 100')
    if args[4..] == ['-f', 'owner=test', '-f', 'name=repo', '-F', 'pr=17', '-F', 'after=null']
      log.call('threads')
      nodes = s['threads'].map do |t|
        node = {'id' => t['id'], 'isResolved' => t['resolved'], 'path' => t['path'],
                'comments' => {'nodes' => t['comments']}}
        node['firstComment'] = {'nodes' => [{'body' => t['body']}]} if args[3].include?(first_comment)
        node
      end
      out = JSON.generate('data' => {'repository' => {'pullRequest' => {'reviewThreads' =>
        {'pageInfo' => {'hasNextPage' => false, 'endCursor' => nil}, 'nodes' => nodes}}}})
    else
      unexpected.call('thread page arguments')
    end
  elsif graphql
    query = args[3]
    t = args[4] == '-f' && args[5].to_s.start_with?('id=') &&
        s['threads'].find { |x| x['id'] == args[5].delete_prefix('id=') }
    if !t
      unexpected.call('unknown thread')
    elsif query.include?('addPullRequestReviewThreadReply') && args.length == 8 &&
          args[6] == '-f' && args[7].start_with?('body=')
      log.call('reply', 'id' => t['id'])
      t['replies'] << args[7].delete_prefix('body=')
      t['comments'] << {'author' => {'login' => 'github-actions'}, 'createdAt' => '2026-11-01T11:30:00Z'}
      out = '{"data":{}}'
    elsif query.include?('resolveReviewThread') && args.length == 6
      if ENV['GH_TOKEN'] == 'resolve-token'
        log.call('resolve', 'id' => t['id'])
        t['resolved'] = true
        out = '{"data":{}}'
      else
        unexpected.call('resolve without RESOLVE_TOKEN')
      end
    elsif query.include?('node(id: $id)') && !query.include?('mutation') && args.length == 6
      log.call('node', 'id' => t['id'])
      out = JSON.generate('data' => {'node' => {'isResolved' => t['resolved'],
                                                'comments' => {'nodes' => t['comments']}}})
    else
      unexpected.call('graphql shape')
    end
  else
    unexpected.call('unknown call')
  end
  File.write(file, JSON.generate(s))
  puts out if code == 0 && !out.nil?
  exit code
MOCK

# Codex's real first-comment format, badge first.
badge = ->(n) { "**<sub><sub>![P#{n} Badge](https://img.shields.io/badge/P#{n}-orange?style=flat)</sub></sub>  Title**\n\nDetails." }
comment = lambda do |login, at|
  {'author' => {'login' => login}, 'createdAt' => at, 'originalCommit' => {'oid' => finding}}
end
# A thread Codex started before the request (baseline) unless `at` says otherwise.
# `later` holds comments after the first one.
thread = lambda do |id, body, path: 'pancetta/src/tx.rs', resolved: false, at: '2026-11-01T10:00:00Z', author: codex, later: []|
  {'id' => id, 'path' => path, 'resolved' => resolved, 'body' => body, 'replies' => [],
   'comments' => [comment.call(author, at)] + later}
end

count = 0
Dir.mktmpdir('pan637-severity-gate-') do |dir|
  gh = File.join(dir, 'gh')
  File.write(gh, mock)
  FileUtils.chmod(0o755, gh)
  state_path = File.join(dir, 'state.json')
  output_path = File.join(dir, 'output')
  script = File.join(dir, 'compute-verdict.sh')
  env = {'PATH' => "#{dir}:#{ENV.fetch('PATH')}", 'MOCK_STATE' => state_path,
         'GH_TOKEN' => 'github-token', 'RESOLVE_TOKEN' => 'resolve-token',
         'REPO' => 'test/repo', 'PR' => '17', 'HEAD_SHA' => h1,
         'RUN_STARTED' => since, 'TRUSTED_LOGIN' => 'trusted', 'GITHUB_OUTPUT' => output_path}
  # Runs compute-verdict under GitHub's default `bash -e {0}` and returns the
  # outcome it wrote, the mock's final state and the step's combined output. It
  # does not raise on outcome=failure. `touched` (default: every thread's path) is
  # the compare API's file list; `is_marked` (default true) is IS_MARKED.
  run = lambda do |threads, touched: nil, is_marked: true|
    File.write(script, body_for.call(threads))
    _, err, syntax = Open3.capture3('bash', '-n', script)
    raise "syntax: #{err}" unless syntax.success?
    state = {'h1' => h1, 'finding' => finding, 'log' => [], 'unexpected' => [], 'threads' => threads,
             'touched' => touched || threads.map { |t| t['path'] }}
    File.write(state_path, JSON.generate(state))
    File.write(output_path, '')
    out, err, status = Open3.capture3(env.merge('IS_MARKED' => is_marked.to_s),
                                      'bash', '--noprofile', '--norc', '-e', script)
    output = (out + err).force_encoding(Encoding::UTF_8).scrub('?')
    result = JSON.parse(File.read(state_path))
    raise "unexpected gh calls: #{result['unexpected']}" unless result['unexpected'].empty?
    raise "compute-verdict exit #{status.exitstatus}: #{output}" unless status.exitstatus == 0
    outcomes = File.readlines(output_path, chomp: true).grep(/\Aoutcome=/)
    raise "expected one outcome line, got #{outcomes.inspect}: #{output}" unless outcomes.length == 1
    result.merge('outcome' => outcomes[0].delete_prefix('outcome='), 'output' => output)
  end
  kinds = ->(r) { r['log'].map { |e| e['kind'] } }
  lines = ->(r, prefix) { r['output'].lines.select { |l| l.start_with?(prefix) } }
  severity_errors = ->(r) { lines.call(r, '::error::Open P0/P1 (or unreadable-severity) Codex finding in ') }
  # outcome=failure, no clean label, and no thread replied to or resolved.
  fails_open = lambda do |r|
    raise "outcome=#{r['outcome']}, expected failure: #{r['output']}" unless r['outcome'] == 'failure'
    log = kinds.call(r)
    raise 'clean label applied on a failing round' if log.include?('labels-post')
    touched = log & %w[reply resolve]
    raise "thread mutated on a failing round: #{touched}" unless touched.empty?
    replied = r['threads'].reject { |t| t['replies'].empty? }.map { |t| t['id'] }
    raise "replied to #{replied}" unless replied.empty?
  end
  # outcome=success with the clean label, nothing replied to or resolved.
  passes_untouched = lambda do |r|
    raise "outcome=#{r['outcome']}, expected success: #{r['output']}" unless r['outcome'] == 'success'
    log = kinds.call(r)
    raise 'clean label not applied' unless log.include?('labels-post')
    touched = log & %w[reply resolve]
    raise "thread mutated: #{touched}" unless touched.empty?
  end
  # outcome=success with the clean label, one "Auto-resolved: ..." reply on `id`
  # and a resolve of it.
  auto_resolves = lambda do |r, id|
    raise "outcome=#{r['outcome']}, expected success: #{r['output']}" unless r['outcome'] == 'success'
    raise 'clean label not applied' unless kinds.call(r).include?('labels-post')
    t = r['threads'].find { |x| x['id'] == id }
    raise "#{id} replies #{t['replies'].inspect}" unless t['replies'].length == 1 &&
                                                       t['replies'][0].start_with?('Auto-resolved: ')
    raise "#{id} not resolved" unless t['resolved'] &&
                                      r['log'].any? { |e| e['kind'] == 'resolve' && e['id'] == id }
    raise 'severity error on a low-severity round' unless severity_errors.call(r).empty?
  end
  check = lambda do |name, &assertions|
    assertions.call
    count += 1
    puts "PASS: #{name}"
  end

  check.call('baseline P1 on a touched file fails and stays open') do
    r = run.call([thread.call('T1', badge.call(1))])
    fails_open.call(r)
    errors = severity_errors.call(r)
    raise "expected one P0/P1 error, got #{errors.inspect}" unless errors.length == 1
    raise "error does not name the file: #{errors[0]}" unless errors[0].include?('pancetta/src/tx.rs (thread T1)')
  end

  check.call('no badge text fails') do
    r = run.call([thread.call('T1', "**Title with no badge**\n\nDetails.")])
    fails_open.call(r)
    raise 'no P0/P1 error' unless severity_errors.call(r).length == 1
  end

  check.call('null first-comment body fails') do
    r = run.call([thread.call('T1', nil)])
    fails_open.call(r)
    raise 'no P0/P1 error' unless severity_errors.call(r).length == 1
  end

  check.call('lowercase badge counts as unreadable') do
    r = run.call([thread.call('T1', '![p2 badge](https://img.shields.io/badge/P2-yellow) Title')])
    fails_open.call(r)
    raise 'no P0/P1 error' unless severity_errors.call(r).length == 1
  end

  check.call('baseline P2 on a touched file auto-resolves') do
    auto_resolves.call(run.call([thread.call('T1', badge.call(2))]), 'T1')
  end

  check.call('baseline P3 on a touched file auto-resolves') do
    auto_resolves.call(run.call([thread.call('T1', badge.call(3))]), 'T1')
  end

  check.call('P10 badge counts as low') do
    auto_resolves.call(run.call([thread.call('T1', badge.call(10))]), 'T1')
  end

  check.call('first badge wins') do
    body = "#{badge.call(2)} The earlier ![P1 Badge](x) finding is fixed; this one is not."
    auto_resolves.call(run.call([thread.call('T1', body)]), 'T1')
  end

  check.call('baseline P0 fails and stays open') do
    r = run.call([thread.call('T1', badge.call(0))])
    fails_open.call(r)
    raise 'no P0/P1 error' unless severity_errors.call(r).length == 1
  end

  check.call('P1 on a file the commit did not touch fails') do
    r = run.call([thread.call('T1', badge.call(1))], touched: ['pancetta/src/other.rs'])
    fails_open.call(r)
    raise 'no P0/P1 error' unless severity_errors.call(r).length == 1
  end

  check.call('P1 with a maintainer reply fails') do
    reply = comment.call('maintainer', '2026-11-01T10:30:00Z')
    r = run.call([thread.call('T1', badge.call(1), later: [reply])])
    fails_open.call(r)
    raise 'no P0/P1 error' unless severity_errors.call(r).length == 1
  end

  check.call('P1 alongside a P2 fails and names only the P1 path') do
    r = run.call([thread.call('T1', badge.call(1), path: 'pancetta/src/high.rs'),
                  thread.call('T2', badge.call(2), path: 'pancetta/src/low.rs')])
    fails_open.call(r)
    errors = severity_errors.call(r)
    raise "expected one P0/P1 error, got #{errors.inspect}" unless errors.length == 1
    raise "wrong path named: #{errors[0]}" unless errors[0].include?('pancetta/src/high.rs (thread T1)')
    raise 'P2 path named' if r['output'].include?('pancetta/src/low.rs')
  end

  check.call('P1 baseline on a rerun prints the P0/P1 message, not the rerun message') do
    r = run.call([thread.call('T1', badge.call(1))], is_marked: false)
    fails_open.call(r)
    raise 'no P0/P1 error' unless severity_errors.call(r).length == 1
    raise 'rerun message printed' if r['output'].include?('This is a rerun with')
  end

  check.call('P1 resolved by a person passes') do
    reply = comment.call('maintainer', '2026-11-01T10:30:00Z')
    passes_untouched.call(run.call([thread.call('T1', badge.call(1), resolved: true, later: [reply])]))
  end

  check.call('P1 resolved by a person passes a bare re-request') do
    reply = comment.call('maintainer', '2026-11-01T10:30:00Z')
    r = run.call([thread.call('T1', badge.call(1), resolved: true, later: [reply])], is_marked: false)
    passes_untouched.call(r)
    raise 'rerun notice missing' unless r['output'].include?('This round is a rerun, not a genuine synchronize')
  end

  check.call('human thread without a badge is ignored') do
    r = run.call([thread.call('T1', 'Please rename this.', author: 'maintainer')])
    passes_untouched.call(r)
    raise 'human thread resolved' if r['threads'][0]['resolved']
  end

  check.call('P1 new this round keeps the new-concern message') do
    r = run.call([thread.call('T1', badge.call(1), at: '2026-11-01T11:30:00Z')])
    fails_open.call(r)
    raise 'new-concern message missing' unless lines.call(r, '::error::Codex raised 1 new concern(s)').length == 1
  end

  check.call('newline in path stays on one error line') do
    r = run.call([thread.call('T1', badge.call(1), path: "a\n::add-mask::secret.rs")])
    fails_open.call(r)
    commands = lines.call(r, '::')
    raise "expected one runner command line, got #{commands.inspect}" unless commands.length == 1
    raise "not the P0/P1 error: #{commands[0]}" unless commands[0].start_with?('::error::Open P0/P1')
    raise "path not on the error line: #{commands[0]}" unless commands[0].include?('a ::add-mask::secret.rs (thread T1)')
  end

  # Each page reaches jq as one --argjson argument, capped at 128 KiB on Linux.
  # 150 untruncated 1,100-byte bodies are about 165 KB; truncated to 200
  # characters they fit.
  check.call('150 threads with long bodies stay under the argument limit') do
    threads = (1..150).map do |n|
      body = badge.call(2) + ('x' * (1100 - badge.call(2).length))
      thread.call("T#{n}", body, path: "pancetta/src/f#{n}.rs", resolved: true)
    end
    raise 'body size' unless threads[0]['body'].bytesize == 1100
    passes_untouched.call(run.call(threads))
  end

  # 220 threads with 200-character bodies are about 155 KB of indented JSON and
  # about 110 KB compact, so this case needs the step to pass the list compact.
  check.call('220 threads stay under the argument limit as compact JSON') do
    threads = (1..220).map do |n|
      body = badge.call(2) + ('x' * (200 - badge.call(2).length))
      thread.call("T#{n}", body, path: "pancetta/src/f#{n}.rs", resolved: true)
    end
    passes_untouched.call(run.call(threads))
  end
end
puts "PASS: #{count} codex severity gate cases"
RUBY
