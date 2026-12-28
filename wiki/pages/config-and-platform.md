---
id: config-and-platform
title: Why the config-merge guardrail, hardware tiers, and decoder budgets?
kind: decision-digest
status: current
maintainer: agent
sources:
  - docs/DECISIONS/config-and-platform.md
  - pancetta-config/src/network.rs
  - pancetta/src/coordinator/effort.rs
  - pancetta/src/coordinator/dsp.rs
  - pancetta-config/tests/serialized_key_consumers.rs
verified:
  commit: eac7aab
  date: 2026-07-07
links:
  - overview
---
This covers three platform decisions: hand-written `ConfigSection::merge_with`
impls, hardware-tier auto-classification, and the budget-governed anytime
decoder. They exist because config layering must preserve operator overrides,
because decode thoroughness should scale to the host CPU, and because one decode
window must be stoppable early under a wall-clock budget yet still return
everything decoded so far. Full digest:
`docs/DECISIONS/config-and-platform.md`.

## Digest

The sharpest gotcha: **`merge_with` field rules are pinned by tests**. A section
whose fields all merge by replacement is `*self = other`, so a new field needs
no merge line. The station, audio, rig, CAT, network and UI merges keep
per-field code (skip-empty sentinels, `Option` replacement, map extend, one
OR), and `merge_rules_tests` lists each rule. Changing a rule, or adding a
non-replace field without a table row, fails
`populated_base_merge_follows_each_fields_rule`; dropping a field fails
`merge_with_carries_every_field` (PAN-371). Tier presets and the
effort→budget mapping (`effort.rs`) are normative in the digest and code — cited,
not restated. Two known limitations (S3 escalation ordering; hot-reload does not
re-seed the effort budget) are documented there.

Tier-probe gotcha (PAN-369): **the probe measures the production workload, and
never on a loaded host.** `probe_hardware_tier` times one embedded off-air busy
window (`basicft8/live_now.wav`) through `run_overlapped_passes`, the join,
`merge_ft8lib_first` and `drop_unresolved_hash_twins`, so the old synthetic-CQ
floor no longer sets the tier; a `ft8lib_stub` build returns a probe error rather
than timing native alone. The cache is schema 2: only a schema-2 entry for the
same CPU, core count and version is a hit (no load read). Schema 1 and
version-stale schema 2 for the same CPU and core count are fallback tiers only. When a probe is due
and the 1-minute load (Linux `/proc/loadavg`, macOS `getloadavg`) is strictly
above `num_cpus::get()`, startup launches nothing, leaves the cache alone,
applies the fallback tier or Moderate (Auto = Standard 250 ms) through the
cache-hit path, and logs `tier probe deferred: …`; the next startup retries.
In a container the host-wide load is compared with the local core count.
Windows has no load average and always probes. Thresholds (400/1200 ms) stay
provisional until quiet-host calibration on target hardware.

Effort-override gotcha (PAN-158): **every `Ft8Config` field `apply_effort_overrides`
writes must also be a `DecoderRebuildKey` field** (`coordinator/ft8.rs`), or the hot
loop adopts the new budget but keeps decoding with the old decoder. Eco and Standard
had identical keys until `fine_sync_enabled` joined it; the
`every_effort_override_field_is_a_rebuild_trigger` guard catches a missing one. Eco's
fine sync is also budget-qualified: it keys on the published budget, not the config,
so it applies only while the 1 ms floor-only budget is published. Eco with a
`budget_ms` override other than 1 runs without it until a live effort cycle publishes
Eco's own 1 ms; an explicit `budget_ms = 1` keeps it on. See
[Eco-preset fine sync](../../docs/DECISIONS/config-and-platform.md#eco-preset-fine-sync-pan-158-2026-10-25).
The second FT8-only policy field is `impulse_robust_llr` (PAN-241): `Some(6.0)` on FT8
at every preset, `None` otherwise, keyed as `impulse_robust_llr_bits` because `f64`
is not `Eq`. See
[FT8 impulse-robust LLR knee](../../docs/DECISIONS/config-and-platform.md#ft8-impulse-robust-llr-knee-pan-162-pan-241-2026-10-27).

Hot-reload gotcha (PAN-601): **the config watcher matches event file names, not
paths.** It watches the config's whole directory, so `should_reload` accepts only
events naming the config's file name or its symlink target's; a log redirected
beside `pancetta.toml` used to feed a reload loop. Names, not paths, because macOS
FSEvents reports canonical paths (`/private/var/...`) and a bare relative config
arrives as `./pancetta.toml`. After a symlink target is replaced by rename, inotify
names later saves only by the target's file name, so the coordinator keeps the
accepted names current (`watch_config_target_dir` → `set_target_files`): the target,
every link of the symlink chain (repointing a middle link names only that link), and,
without `--config` while `pancetta.toml` is absent, the merged loader's other names.

Second gotcha (PAN-90): **a new config struct needs container-level
`#[serde(default)]` and a `Default` impl**, or `pancetta-config/tests/partial_tables.rs`
fails — every table must accept a partial table. Record/map entry types are the
only allowlisted exceptions. Config snippets added to `README.md` or top-level
`docs/*.md` are loaded by `tests/docs_snippets.rs` and must parse with zero warnings.
PAN-323 adds two more doc-drift guards in the same crate: `tests/config_md_tables.rs`
checks every `| Key | Type | Default | Notes |` table in `docs/CONFIG.md` against the
real loader and `Config::default()` (key existence is judged by loader acceptance —
an `Option` field absent from serialized defaults is still a real key, and `absent`
in the Default column means no default, never `""`), and
`tests/architecture_drift.rs` regenerates the coordinator module table in
`docs/ARCHITECTURE.md` from `ls pancetta/src/coordinator`
(`PANCETTA_REGEN_DOCS=1 cargo test -p pancetta-config --test architecture_drift coordinator_module_table_is_current`).

Malformed-config startup boundary (PAN-301): **a discovered `pancetta.toml`
that exists but does not load — parse error or validation error — is fatal at
every entry point; only a *missing* discovered file is a normal first run on
defaults.** Plain `--headless` startup exits 1 naming the file and the TOML
source line before the coordinator is built, and startup without
`--headless` does the same whenever stdin is not a terminal. The de-brick
offer (`Re-run first-time setup?`, default No) requires a terminal on stdin
and is also off for `--wav`/`--replay`; declining exits 1 and leaves the file
untouched, accepting enters the first-run wizard, which backs the file up on
save. `config --validate` prints the parse error and exits 1 without ever
prompting, terminal stdin included; an explicit `--config` file fails closed
through a separate branch that does not offer the wizard. Proven by the
process tests in `pancetta/tests/config_cli.rs`:
`headless_startup_refuses_broken_config`,
`nonterminal_syntax_error_never_offers_repair`,
`interactive_broken_config_offers_repair_and_decline_preserves_file`,
`interactive_syntax_error_accept_enters_setup`, and
`terminal_validate_syntax_error_never_offers_repair`.


Queue recovery gotcha (PAN-150): restoring a missing native queue rule does not
schedule a retry. Rerun the failed handler after restoration. An interrupted
bot-owned pause can repair its missing provenance marker on handoff rerun;
human pauses remain in force. See
[Interrupted native queue recovery](../../docs/DECISIONS/config-and-platform.md#interrupted-native-queue-recovery-pan-150-2026-10-20)
for ownership checks and recovery limits.

Codex gate gotcha (PAN-249): **a job skipped by its `if:` publishes a `skipped`
check-run only under its own job name**, so since `wait-for-codex.yml`'s
producer was renamed away from the required `Codex review clean` name, a
skipped producer leaves that required check missing. Dependabot PRs therefore
go through the producer, which publishes the managed check as a completed
success with the `hagale-agent` App token. A `pull_request_target` run for a
PR into `main` gets Actions secrets even when Dependabot triggers it;
`pull_request` and `push` runs do not, and neither does a `pull_request_target`
run whose base branch Dependabot created. The pass-through applies no `codex-clean:<sha12>` label, so
`ci.yml`'s label gate still skips Dependabot. Publishing the check does not
admit Dependabot PRs to automatic merge. See
[Dependabot pass-through publishes the required Codex check](../../docs/DECISIONS/config-and-platform.md#dependabot-pass-through-publishes-the-required-codex-check-pan-249-2026-11-01).

Codex gate gotcha (PAN-637): **an unresolved Codex thread badged P0 or P1, or
with no readable `P<n> Badge`, keeps the `Codex review clean` check red on every
round until a person resolves it.** A new push does not clear it, and the
auto-resolve loop never resolves one; only P2 and P3 threads auto-resolve when
their file changes. To unblock, resolve the thread on purpose, then push or
re-request Codex review. The verdict step cuts each first-comment body to 200
characters and keeps the thread JSON compact, because the thread list reaches jq
as one argument (128 KiB cap). See
[Codex gate keeps P0 and P1 findings open](../../docs/DECISIONS/config-and-platform.md#codex-gate-keeps-p0-and-p1-findings-open-pan-637-2026-12-25).

Toolchain gotcha (PAN-56): **`rust-toolchain.toml` pins an exact Rust release
(`1.98.0`, matching the Catalyst runner image), and the `dtolnay/rust-toolchain`
steps in `ci.yml`, `demo-assets.yml` and `release.yml` pass the same
version as `toolchain:`.** Bump the channel and all of those inputs in one PR. A missed input still builds with the
pinned compiler, because rustup's override wins, but that job downloads a second
toolchain and its rust-cache key churns. See
[Exact Rust toolchain pin](../../docs/DECISIONS/config-and-platform.md#exact-rust-toolchain-pin-pan-56-2026-10-21).

DSP gotcha (PAN-70): **any change between two known dial readings, even 1 Hz
within a band, discards the DSP's in-flight audio**, because each decode window
carries one dial snapshot. A 0 read is "unknown" and changes nothing, and only a
band change also resets the waterfall noise floor. The guarantee covers
transitions the DSP observes between reads. Audio batches carry no dial tag,
so queued audio and a retune and return between two reads are not caught.
Retuning can cost a decode window. Don't add a deadband without measured CAT
jitter. See
[Dial-change in-flight-window flush](../../docs/DECISIONS/config-and-platform.md#dial-change-in-flight-window-flush-pan-70-2026-10-24).

PAN-261 adds top-level `[alerts]` and `[watchlist]` sections and optional
`[autonomous].pounce_min_tier`. Defaults leave tier admission unset and all
alert channels disabled. `Config::set_watchlist_pinned_in_file` replaces only
the pin array through the secure atomic, comment-preserving writer. The relay
persists changed snapshots, including completion removal; do not write from
the TUI render loop. These settings require restart. See
[tier alerts and operator watchlist](../../docs/DECISIONS/2026-11-04-tier-alerts-and-watchlist.md).

Microphone diagnosis gotcha (PAN-266): `doctor` queries the running process's
AVFoundation audio authorization independently in its microphone-permission row.
The audio-level row also uses it after a successful silent capture.
Silence alone does not prove missing permission. Authorized or unknown status
keeps the generic FLAT LINE advice; zero captured samples remain a capture error.
macOS may attribute approval to pancetta or its terminal launcher, so the fix
names both. The query never requests access or changes privacy settings.
Native launcher identity and approval recovery still need verification on a Mac.

Service readiness gotcha (PAN-335): spawning an audio thread or decoder task
does not mean initialization succeeded. Owner readiness must follow successful
stream start or decoder construction and clear on owner exit. READY also waits
for full startup and the rig loop. The watchdog sends only after completed
coordinator health passes, so a second heartbeat task would hide the failure
it is supposed to detect. Receive-only systemd host qualification is still
pending. See [the service liveness decision](../../docs/DECISIONS/config-and-platform.md#service-liveness-and-field-diagnostics-pan-335-2026-11-12).

Rig-model gotcha (PAN-340): **`rig.model` resolves through one offline
catalog, and that catalog is not the qualification table.** Acceptance comes
from the vendored Hamlib 4.5.5 `rigctl -l` snapshot
(`pancetta-hamlib/data/rigctl-4.5.5.txt` → generated
`model_catalog_generated.rs` → `model_catalog.rs::resolve_model`); hardware
test status lives only in `SUPPORTED_RIGS` (`models.rs`), whose IDs are
compile-time lookups by `RIG_MODEL_*` macro. `pancetta-config` depends on
`pancetta-hamlib` (default features off) for the pure resolver — config
validation never builds a client. Numeric IDs win over names: bare `"950"`
is model ID 950, `"Barrett 950"` is 32002. Validation rejects unknown,
malformed (`"1045 -t 4532"`), zero, signed and overflowed numerics, and
ambiguous names (`SW/FM radio`), each with the shared resolver message;
empty and `Generic` stay placeholders. Snapshot-refresh gotcha: after
re-capturing the data file you must rerun
`python3 pancetta-hamlib/scripts/generate_model_catalog.py` (the
`catalog_generation_is_current` test fails otherwise) and regenerate
`docs/SUPPORTED_RIGS.md`; upstream reuses one macro for two rows
(RIG_MODEL_FT450 → 1027 and 1046), so curated tables must pin macros only
the catalog carries once.


## What can a PAN-302 reload change?

See `docs/CONFIG.md` for the exact allowlist. Never replace the whole running
snapshot: rig interface enablement also controls shutdown unkey behavior.
Do not rebuild the autonomous operator to refresh policy; it owns CQ attempts,
sequencer state and spectral history. Keep file permission apart from runtime
intent, and initialize intent once, so reloads and supervisor restarts cannot
undo an operator pause. Lead/parity belong to new attempts; the late cap must
also be read at key-time. Receive preset saves take effect on a later band
crossing and must not write CAT immediately.

PAN-293: recent-failure scoring history stores the latest monotonic timestamp per
resolved callsign, shared by cloned lookups. Reads and recordings prune entries
at the window boundary. `[autonomous] recent_failure_window_secs` is seeded at
startup, defaults to 1800 seconds, and requires restart; zero disables history.

## Why can deleting dead code break the config-key guard? (PAN-624)

`every_serialized_key_has_a_reference` (`pancetta-config/tests/serialized_key_consumers.rs`)
counts identifiers in every non-test source file outside `pancetta-config` and `pancetta-research`,
dead code included. A never-read key can pass only because dead code elsewhere has a field
with the same name: `audio.processing.bandwidth.filter_type` survived on `pancetta-dsp`'s unused
`FilterConfig`. When you delete a module, run `cargo test -p pancetta-config --test
serialized_key_consumers`. If a key is orphaned, retire it through `REMOVED_SETTINGS`; do not add
a fake reference. The guard has no per-key exemption.
