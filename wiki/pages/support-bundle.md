# What will bite you about the support bundle?

PAN-568. `pancetta support-bundle --output FILE` writes one redacted
`.tar.gz` for a bug report. The gotchas below are the ones the tests exist
for.

- **TOML errors quote the source line and type errors quote the value.**
  A TOML parse error's message carries the offending line, and a type error
  carries the literal value (`invalid type: string "hunter2-test",
  expected u32`). Anywhere a bundle must show *why* a config failed to load,
  use `pancetta_config::describe_load_failure`, which names the kind and
  the line only. The live doctor keeps the full message on the operator's
  own screen on purpose.
- **Any subcommand that runs after `init_logging` appends to today's log.**
  A diagnostic command that collects logs must return before logging
  starts, like `completions` and `support-bundle` do in `main()`; running
  through `async_main` writes three lines into the very file being
  collected.
- **Doctor's audio enumeration opens ALSA devices.** Reusing the live
  doctor checks unchanged would open audio devices (and print ALSA errors
  on hosts without them). The offline registry (`doctor::build_offline_checks`)
  replaces those rows with `WARN` "not checked" rows; `CheckStatus::Warn`
  already meant "or unverifiable here", so no new status value is needed.
- **Serialized config carries every secret.** `Config` derives
  `Serialize`; `toml::to_string(&cfg)` prints every password and token.
  Apply `Config::redacted()` first, then scrub structured values before
  writing TOML or JSON. A matching number or boolean becomes a string so
  the redaction marker does not break the file's syntax.
- **A size-limited log read can start inside a secret.** Skip the first
  line fragment before redaction. If the read contains no newline, omit it.
- **TOML writes a quote-bearing secret raw while JSON escapes it.** A
  password like `pa"ss\word` serializes to TOML as `password = 'pa"ss\word'`
  and to JSON as `"pa\"ss\\word"`. The value pass searches each secret raw,
  JSON-escaped and TOML-escaped, so both forms are removed from logs.
- **`pancetta-core` publishes** (I24), so `redact_all` is public API: it
  replaces every secret occurrence whole-text without the trim and clip
  `sanitize_error_body` adds for display. Keep `sanitize_error_body` a thin
  wrapper over it so the two agree on span merging.
- **An unparsed config means unreadable secrets.** The secret values in a
  file that does not parse cannot be read, so the config text *and* the logs
  are left out; the manifest says why and the command still exits 0.
- **A symlink named like a log is never followed** — `symlink_metadata`
  decides regularity, and the entry is listed in the manifest as
  `not a regular file`.
