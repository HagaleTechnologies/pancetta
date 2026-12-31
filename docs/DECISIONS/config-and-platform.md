<!-- Covers: config merge, hardware tier, band-switch/dial-change flush, decoder harness/speed. Content moved from CLAUDE.md 2026-07-07.
     For current behavior trust the code and specs in `docs/superpowers/specs/`. -->

# Config and platform

## `merge_with` field-drop bug postmortem (FIXED 2026-07-05)

Several hand-written `ConfigSection::merge_with` impls silently dropped fields added after the impl was written, reverting them to compiled-in defaults regardless of the operator's config file. Root-caused via a live operator report (QRZ Logbook upload enabled in `pancetta.toml` but never firing): every `merge_with` is a manually-maintained list of `self.field = other.field` lines, so a field added to the struct later is trivially forgotten and the bug is invisible (both the parse and the validation pass — only the *merge* silently drops it). Confirmed two real, currently-consumed bugs and fixed both:

- `NetworkConfig::merge_with` only copied `psk_reporter`/`wspr`/`dx_cluster`/`web_api`/`proxy` — `tls`, `rate_limiting`, `reliability`, `cqdx`, `clublog`, `qrz_logbook`, `lotw`, `eqsl`, `qrz_xml`, `remote_gateway`, `station_agent` were never merged. Fixed in `pancetta-config/src/network.rs`; regression test `merge_with_carries_over_every_opt_in_integration`.
- `StationConfig::merge_with` never merged `tx_late_max_ms`/`tx_self_parity`/`ptt_lead_ms` — these drive the live TX-slot scheduler and PTT keying lead time in `coordinator/tx.rs`, so an operator customizing any of the three via config would always get the compiled-in defaults (8000ms / Auto / 80ms) instead. Fixed in `pancetta-config/src/station.rs`; regression test `merge_with_carries_over_tx_timing_fields`.
- Also closed `AudioConfig.bit_depth` (`pancetta-config/src/audio.rs`) opportunistically — currently unused elsewhere in the codebase, so not user-impacting today, but the same latent bug.
- **Audited and left alone (real gaps, but currently inert — nothing in the codebase reads these fields, so they don't affect behavior today):** `UiConfig` (`typography`/`colors`/`panels`/`accessibility`/`animations`/`toolbars`/`status_bar`/`keyboard`/`logging`/`spectrum`, plus most of `WindowConfig`) and `CatInterfaceConfig` (`data_bits`/`stop_bits`/`parity`/`flow_control`/`timeout_ms`/`protocol`/`termination`/`response_timeout_ms`/`retry_count` — only `port`/`baud_rate`/`enabled` are actually wired to hamlib). Worth fixing if/when any of these get wired up; not worth the churn while they're dead config. These were closed later: both types now carry every field, and the guards named below enforce it.
- **Process gap (closed).** Nothing enforced that a new field got a `merge_with` line, so this class of bug could recur. Two structural tests in `pancetta-config` now close it. `merge_guard::merge_with_carries_every_field` (`pancetta-config/src/lib.rs`) merges a fully non-default source into `Default` for every section and fails when a serialized field reverts. `merge_rules_tests::populated_base_merge_follows_each_fields_rule` (PAN-371, `pancetta-config/src/lib/tests/merge_rules_tests.rs`) merges a populated, an emptied and a cleared overlay into a populated base, per section and through `Config::merge_with`, and fails when any field's rule changes. The field-specific `merge_with_*` regression tests stay.

## Merge rules: plain copy unless listed (PAN-371, 2026-11-18)

A section whose fields all merge by replacement merges with `*self = other;`. The eleven field-by-field copies (`FoxConfig`, `DatabaseConfig`, `WsjtxUdpConfig`, `RemoteGatewayConfig`, `AutonomousConfig`, `ContestScoringConfig`, `HoundConfig`, `DuplicateCheckingConfig`, `TxPlacementConfig`, `DecoderConfig`, `LoggingConfig`) assigned every field of their struct unconditionally, so the change kept every merge result. They join `AlertsConfig`, `WatchlistConfig` and the nested audio and rig wrappers. A field added to one of these structs needs no merge line.

Six section merges and `Config::merge_with` keep per-field code, and `pancetta-config/src/lib/tests/merge_rules_tests.rs` lists each rule:

- `StationConfig`, `AudioConfig`, `RigConfig` and `CatInterfaceConfig` keep the base when the overlay holds an empty string, zero or empty list (`SkipEmpty`), replace an `Option` only when the overlay has `Some` (`SkipNone`), and extend their custom maps (`Extend`).
- `UiConfig` keeps the base `theme` and `layout` when the overlay's is empty, ORs `accessibility.high_contrast`, and extends `custom_widgets`.
- `NetworkConfig` extends `custom_services`.
- `Config::merge_with` replaces `contest` only when the overlay has one. The base keeps its `metadata`, appends the overlay's `sources` and stamps `last_modified`.

The `SkipEmpty` rules govern file-to-file merges. Environment overrides apply directly to their nine target fields at the environment source's priority, so an override leaves every unrelated file setting intact. Empty strings and parsed zeroes leave their target fields unchanged; malformed numbers are ignored. PAN-460 changed the environment source without changing PAN-371's file merge rules.

Rejected: a derive macro, which needs a proc-macro crate for about a dozen impls, and a default `ConfigSection::merge_with`, which would let a new section that needs a sentinel compile without anyone choosing its rule.

Adding a field to a replace section needs nothing. Adding a field with another rule to a section with per-field code needs the merge line and a row in that type's rule table. Adding a section needs an `assert_carries_all` call in `merge_guard` and an `assert_rules` case in `merge_rules_tests`; the test's check that its section list matches `Config`'s keys fails until the `assert_rules` case exists.

To verify section coverage (PAN-371 AC6), run `cargo test -p pancetta-config --lib merge_rules_tests`. The populated-base test checks the list against the keys serialized by `Config::default()`, excluding metadata, and exercises the optional contest section separately. A second test, `config_merge_keeps_base_metadata_and_appends_sources`, checks metadata. To verify that the guard catches a missing delegation, remove `self.fox.merge_with(other.fox);` from `Config::merge_with` in a disposable checkout and rerun the command. The populated-base test should fail on `/fox/max_streams`. Restore the delegation and both tests should pass. [Merge rule tests](../../pancetta-config/src/lib/tests/merge_rules_tests.rs) · [Config merge](../../pancetta-config/src/lib.rs)

## Hardware-tier auto-classification

`pancetta/src/coordinator/tier.rs`, hb-216 S2: on coordinator startup, the host is classified into Fast / Moderate / Slow via a background `probe_hardware_tier(10)` call (or a cache hit from `~/.pancetta/tier_cache.json` keyed on `(cpu_model, core_count, pancetta_version)`). Moderate/Slow tiers flip the `scoped_fast_path: Arc<AtomicBool>` (replaces the old env-var read in the FT8 hot loop) — this mechanism is unchanged. Operator override: `PANCETTA_SCOPED_FAST_PATH=1` forces on, `=0` forces off, both skip the tier-driven `scoped_fast_path` decision. **Tier-driven `Ft8Config` rewrites retired (decoder-speed-overhaul Task 14):** the old ad-hoc per-tier `Ft8Config` field rewrites (Fast preset `mp=2, ldpc=200` retired Batch 83; Slow preset `max_decode_passes=1` + `max_sync_candidates=150` from Batch 78/72) are gone — `apply_tier` no longer touches `Ft8Config` at all. Tuning decode thoroughness per tier is now owned by the **`[decoder]` effort-preset system** (`pancetta/src/coordinator/effort.rs`): `preset_budget_ms(effort, tier)` maps a `DecodeEffort` (`Auto`/`Eco`/`Standard`/`Deep`/`Max`, config `[decoder].effort`) — plus, for `Auto`, the probed `HardwareTier` — to a per-window wall-time budget in ms, published with the decoder config derived from it as one `DecodeWindowConfig` behind one lock (Task 12; PAN-164) that the FT8 decode loop reads once per window. An explicit `[decoder].budget_ms` always overrides the preset. Seeded at coordinator startup (assuming Fast until the tier is known) and re-seeded once the tier resolves (cache hit or background-probe completion, mirroring how `scoped_fast_path` itself gets re-applied). Spec: `docs/superpowers/specs/2026-06-04-hb-216-s2-tier-wiring-design.md` (tier probe) and `docs/superpowers/specs/2026-07-06-decoder-speed-overhaul-design.md` §6.1 (effort presets).

## Dial-change in-flight-window flush (PAN-70, 2026-10-24)

`pancetta/src/coordinator/dsp.rs`: when the dial moves, the shared `operating_frequency_hz` atomic flips but the DSP `ft8_buffer` still holds up to a full window of audio captured on the old dial. Each emitted `DecodeWindow` carries one dial snapshot (`cur_dial_hz`, PAN-67), so any buffered old-dial audio is reported at the new dial: phantom stations after a band change, and frequencies off by the retune delta after an intra-band retune. The original band-switch flush covered only the first case. PAN-70 covers both.

**Policy.** Once per audio batch, after the batch is appended and before the waterfall row or decode window, the DSP reads the dial once and calls `apply_dial_change`. `dial_flush_decision` compares that read with `last_known_dial_hz`, the last nonzero reading:

- A 0 read (no rig, not yet polled, dropped read) keeps the reference and the audio. A→0→A does not flush. A→0→B flushes when B arrives.
- The first nonzero read seeds the reference without flushing.
- Any other inequality flushes, including a 1 Hz move within a band and moves between dials outside the band table. The comparison is exact, with no deadband.
- A flush clears the whole buffer, including the batch that exposed the change, since that batch's acquisition dial is unknown. It also resets the waterfall sample cursor and advances the reference.
- The waterfall noise-floor history (`bin_history`) is cleared only when `is_band_change(old, new)` is true, so an intra-band nudge keeps the floor warm. `is_band_change` itself is unchanged, and so are its band-scoped callers.

**Scope of the guarantee.** It covers transitions the DSP observes between two known readings. Audio batches carry no dial tag, and CAT updates a separate atomic. So audio queued upstream before a retune, CAT readback latency, and an A→B→A move completed between two reads are not detected. Closing those gaps needs capture provenance (timestamps or dial tags on audio batches), which is out of scope. Windows already handed to the decoder keep their snapshot. Already-decoded consumers (PAN-69 stale-band rejection, PAN-146 parity checks) still compare at band granularity. Exact audio invalidation does not make exact-frequency rejection right for them.

**Accepted cost.** Retuning discards audio that might have decoded, and a dial that keeps moving can prevent a full window from accumulating. The policy prefers a truthful dial over keeping audio it would mislabel. The post-flush schedule is unchanged: the DSP's `SlotTimer` deadline, `boundary_anchored_slice` and DT correction are not touched. A deadline that passes while the buffer refills fires as soon as the buffer reaches the window length, as it already did after a band change or at startup. That early window can be shorter than the anchored layout, and its DT is not corrected for it. If flushes continue more than about 2.4 s past a missed deadline, the deadline falls over one slot behind before the buffer refills. The DSP's slot-clock timer (PAN-358) then re-anchors it as a lag, flushes, and logs `DSP decode window more than one slot late; re-anchored to UTC (no clock step)` on `pancetta::slot_clock`. It clears only the audio gathered since the last flush. No recovery time is guaranteed. The old claim that a full window rebuilds about 12.64 s later does not hold in general.

**Rejected and deferred.** A 100 Hz tolerance (proposed in the PAN-70 research) was rejected. It keeps mixing for small retunes, and because its reference stays frozen between flushes, two reads 99 Hz either side of it differ by 198 Hz without a flush. No measured CAT readback jitter or operator retune frequency supports any threshold. Hamlib reports integer Hz. If unstable readback ever causes repeated flushes, measure it before adding a deadband. Splitting the buffer into per-dial segments would keep more decodes during frequent tuning, but needs new timing, overlap and emission bookkeeping. Reconsider it only for a stated decode-continuity requirement backed by operating data.

Tests: `dial_flush_tests` (decision table), `dial_change_state_tests` (buffer, cursor, history and reference effects, sequences such as A→B→A and A→0→B) and `dial_change_signal_tests` (real FT8 audio: a complete message on the old dial is never decoded under the new dial; a clean new-dial message decodes after the flush).

## Decoder research harness

`pancetta-research/`, `research/`, `scripts/research-env.sh`: a local-only iteration harness for improving the decoder. Excluded from `default-members` and CI by construction. Spec: `docs/superpowers/specs/2026-05-18-decoder-research-harness-design.md`. Plans 1-3 complete; the loop is operational. Run `./scripts/research-env.sh --status` to see active experiments; read `research/hypothesis_bank.md` for the current backlog.

## Live rig-config switch, and why the hot-reload scaffolding stays dead (2026-09-02)

PAN-59 (user report: switching rig config today requires re-running `pancetta setup` and
restarting, unlike audio's live device picker). Considered wiring up the existing
`classify_config_reload` (`pancetta/src/coordinator/health.rs:112`, already classifies `rig` as
`SafeLive`) + `pancetta_config::ConfigHotReload` file-watcher (`pancetta-config/src/hot_reload.rs`)
— both confirmed to have **zero production call sites** (only direct unit tests). Rejected: it's a
*file-watch* reload, not an in-TUI operator action, so wiring it would be a bigger, differently-
shaped change than reusing the already-proven `TuiCommand::SelectDevice` pattern. Built a dedicated
`TuiCommand::SelectRig` + ratatui modal instead, reusing the existing crash-restart reconnect pair
(`teardown_hamlib()` → `start_hamlib_component()`, `pancetta/src/coordinator/hamlib.rs`) routed
through a new channel `run_main_loop` consumes (Hamlib's reconnect needs `&mut
ApplicationCoordinator`, unlike audio's independent cpal-stream-reopen). No named rig-profile
concept added — out of scope. Full design: `docs/superpowers/specs/2026-09-02-pan-59-live-rig-switch-design.md`.

## Config file watch: live remote-access revocations, everything else restart-required (2026-10-14)

PAN-103. `docs/CONFIG.md` promised that most keys hot-reload within a second, but nothing in the
binary constructed the watcher, so every edit — including revoking a remote client — needed a
restart. The coordinator now starts `pancetta_config::ConfigHotReload` on its `config_path` when
that file's directory exists, re-reads the file once a burst of watcher events settles, and hands the result to
`run_main_loop` → `handle_config_reload` (`pancetta/src/coordinator/config_reload.rs`). Each edit is
measured against the file's previous content, not the running config, because the running config
can also hold values from other config files and `PANCETTA_*` environment variables.

- **Live, never deferred (revocation direction):** the station-agent and WSJT-X UDP consent bits
  (audited `LocalConsentChanged`), `tx_allow_list` removals (sets pruned under the arm lock, armed
  client disarmed `authorization-revoked`, `authz_generation` bumped so the session loop's
  `reconcile_authorizations` evicts the peer and deny-lists its hello `jti` — the PAN-96 path; the
  config edit is now the only static-config bumper), and `station_agent.enabled = false` (session
  and poll tasks removed from `named_task_handles` before abort so the supervisor never counts a
  crash, `fail_safe_disarm_remote_tx`, restart into the inert drain). The TX worker's key-time and
  ≤50 ms playback re-checks do the pending-work invalidation and playback interruption; the TX path
  is unchanged.
- **Consent off gates, it does not disarm.** Re-enabling consent re-allows an arm that is still
  inside its TTL and heartbeat window. Removing the client from `tx_allow_list` is the kill path.
- **Restart-required, said in a diagnostic naming the keys:** allow-list additions,
  `enabled = true`, the agent's transport/identity fields, and every other key. Only the applied
  remote-access fields are written into the shared `config` snapshot. Writing the whole reloaded
  config there was rejected: running code reads that snapshot (the shutdown PTT-off safety net reads
  `rig.interface.enabled`), so a restart-required key would be half-applied. Every edit still goes
  through `classify_config_reload`; C19-latched fields are never written, so they cannot clobber a
  QSO.
- **cqdx-integrated stations:** the authorization poll stays authoritative; a TOML removal is
  evicted at once but a later poll re-admits an edge cqdx still returns.
- The PAN-59 decision above (live rig switch via a TUI command rather than the watcher) stands; the
  watcher now exists but does not reconnect the rig.
- **Deletion is a change; the directory is always watched.** `should_reload` used to drop every
  `Remove` event, so on a backend that reports a deletion only as a removal (Windows), deleting
  `~/.pancetta/pancetta.toml` left the consent and allow-list it granted live. A removal now
  triggers the merged reload, which falls back to the remaining sources; with `--config` the loader
  fails and the last good config stays (falling back to defaults there would silently replace the
  operator's whole configuration). When the file is missing after the settle, the forwarder settles
  once more before loading, so an editor's remove-then-create save is not read as a deletion (a
  spurious revocation would hold until restart, since grants are restart-required). The watcher
  starts whenever the path's directory exists rather than only when the file existed: sampling
  existence after the startup load raced a deployment replacing the file and could leave the
  station unwatched for its lifetime. Plumbing "did the loader read this path" out of the loader
  was rejected as more code for the same result.

## Decoder speed overhaul — budget-governed anytime decoder

PAN-7 added the default-off `Ft8Config::ft8lib_sync_seeds_enabled` research path, which runs the vendored MIT ft8_lib candidate finder on pass-0 audio, translates and re-scores its positions on pancetta's Costas lattice, and unions them before truncation. The design is in `docs/superpowers/specs/2026-08-03-ft8lib-sync-seed-union-design.md`; the sixteen cap-200/cap-400 scorecards are under `research/scorecards/pan7/`; and the verdict is recorded in `research/experiments/2026-08-03-ft8lib-sync-seed-union-declined.md`. Both caps produced exact seeded/control nulls: hard-jt9-rich and curated-hard ΔTP=0 with 95% CI `[0,0]`, Δunverified=0, synth recovery unchanged, and noise stayed at the same 1/1000 baseline (incremental ΔFP=0). Seed-survival counters confirmed that representable ft8_lib positions were already present on the exhaustive native lattice and did not survive as novel candidates. The standing TP gate therefore failed and the flag remains `false`; only a separate negative-dt/slot-edge design warrants reopening.

`pancetta-ft8/src/decoder.rs`, `pancetta/src/coordinator/effort.rs`, `pancetta-config/src/decoder.rs`, `pancetta-tui/src/tui_runner.rs`; spec `docs/superpowers/specs/2026-07-06-decoder-speed-overhaul-design.md`, plan `docs/superpowers/plans/2026-07-06-decoder-speed-overhaul.md`, ledger `.superpowers/sdd/progress.md`, final report `research/experiments/2026-07-06-decoder-speed-overhaul-final.md`: a 16-task subagent-driven-development effort making one decode window an **anytime algorithm** — always produces the same result if allowed to run to completion, but can be stopped early under a wall-clock budget and still return everything decoded so far. **Phase 1 (Tasks 1-7, mechanical/A/B fixes):** lazy BP trajectory + array returns (no per-call 17.4KB alloc on the convergent path), OSD sort-key precompute, flattened contiguous spectrogram storage (kills a triple-`Vec` pointer-chase in the Costas kernel), a piecewise Padé `fast_atanh` (`pade_atanh=true`, Padé for `|x|≤0.95` else `ln` — the *raw* Padé form failed its hard-200 A/B gate and was replaced by the piecewise fallback before shipping), and an f32 real-input FFT + f32 spectrogram (`SpecScalar=f32`, `realfft`). Measured on the profiling harness's one fixture (`cargo run --release -p pancetta-ft8 --example profile_decode -- native 10`, `tests/fixtures/wav/wsjt/210703_133430.wav`): **multi-thread 144.01→107.18 ms/window (-25.6%), single-thread 246.43→189.63 ms/window (-23.1%)** — see `research/experiments/2026-07-06-phase1-checkpoint.md` for the full A/B table. This is *less* than the plan's originally-hoped ~60-100ms/~75% reduction: that bigger estimate assumed the stacked effect under a workload that stresses BP/OSD/FFT harder than this one 8-message fixture does — the corpus-level (hard-200) per-task deltas (Padé -16.0% elapsed, f32 FFT -3.8% elapsed) are consistent with the smaller single-fixture number. One planned flip (Task 6, `costas_half_loop_disabled`) was investigated and **did not ship**: the plan's own text asserted Batch 92 supported flipping it, but Batch 92's actual recorded verdict (`research/experiments/2026-06-12-batch-92.md`) was the opposite (flipping costs real recall, explicit do-not-ship) — Task 6 independently re-confirmed this on hard-200 (Δrec=-58) and correctly declined the flip per the standing "gate fails → no flip" rule. **This corrects the plan document's own factual error for future readers: Batch 92 never supported the flip.** **Phase 2 (Tasks 8-12): `DecodeBudget`/`DecodeBudgetReport` + per-window anytime staging.** Decode work is split into ranked stages, each checkpointed against a `DecodeBudget` (unlimited in tests/CI/research harness by construction — no wall-clock reads on the eval path): **S1-floor** (top-ranked sync candidates, unconditional — same recall as the legacy single-pass decoder), **S2-rest** (remaining candidates, budget-gated), **S3** (BP escalation ladder — a floor-then-continue-to-deep BP retry for candidates that fail at the floor iteration count; ships with `escalation_enabled=false` — its own A/B data showed BP iteration count is a small fraction of total decode cost for this decoder, Costas/FFT dominate, so flipping it wasn't worth it, same data-driven non-flip pattern as Task 6), **S4-cross-cycle**, **S5-multipass**, **S6-joint-pair**, **S7-a7** (the existing recall-boosting stages, now each individually budget-gated rather than always running to completion). The coordinator wires a real wall-clock deadline via a per-window budget (`0` = the protocol ceiling until Phase 3 seeds it), since PAN-164 published together with the decoder config as one `DecodeWindowConfig`. **KNOWN LIMITATION (S3, currently inert since escalation ships disabled):** the BP escalation ladder escalates **inline, in candidate sync-score-rank order** — NOT the plan's originally-envisioned design of collecting all floor-failures, sorting by parity/promise, and escalating the most-likely-to-succeed candidates first. Harmless today (escalation is off and all production paths use `DecodeBudget::unlimited()`), but if ever enabled under real time pressure, a tight budget could be spent on an early low-promise candidate while skipping a later near-certain one — flagged as a TODO, not built to the original spec. **Phase 3 (Tasks 13-15): operator control surface.** `[decoder]` config section (`effort: DecodeEffort` = `Auto`/`Eco`/`Standard`/`Deep`/`Max`, default `Auto`; `budget_ms: Option<u64>` explicit override, always wins over the preset). `preset_budget_ms(effort, tier)` (`pancetta/src/coordinator/effort.rs`) maps preset+tier to a per-window ms budget — `Eco`=1ms (floor-only, deliberately *not* 0/unlimited — a 1ms budget deterministically stops after S1-floor), `Standard`=250ms, `Deep`=1000ms, `Max`=0 (unlimited), `Auto`→ tier-derived (`Slow`=1, `Moderate`=250, `Fast`=1000). This **subsumes and deletes** the old ad-hoc per-tier `Ft8Config` rewrite hack (Fast `mp=2,ldpc=200` / Slow `max_decode_passes=1,max_sync_candidates=150`) — `apply_tier` no longer touches `Ft8Config` at all; tuning decode thoroughness per tier is now entirely the effort-preset system's job. Seeded at coordinator startup (assumes `Fast` before the tier is known) and re-seeded on tier-probe completion (cache hit or background probe). Live operator control via the **`e`** TUI key (`CycleDecodeEffort` → `Eco→Standard→Deep→Max→Auto→Eco`, no optimistic local flip — waits for the coordinator's authoritative `DecodeEffortUpdate` echo before updating the status chip), persisted to `~/.pancetta/tui_state.json`. **KNOWN LIMITATION: config hot-reload does NOT re-seed the effort budget.** Investigated and found genuinely infeasible today, not a corner cut: `pancetta_config::ConfigHotReload`'s file watcher exists but is never constructed anywhere in the coordinator crate — hot-reload is a documented, deliberate no-op (so a reload can never clobber latched QSO state). Only coordinator startup and tier-probe completion seed the budget; a config-file edit to `[decoder]` takes effect only on restart (the `e` key is the only *live* control). **Validation:** full workspace suite green throughout every task; decode counts on every WAV fixture unchanged from the pre-Phase-1 baseline (BIT-EXACT tasks) and A/B-gated on hard-200/hard-1000 (perf tasks) per the standing bootstrap-CI ΔFP≤2×ΔTP rule. **Remaining:** on-air soak (operator-gated, per spec §7.5 — compare `deep` vs `auto` effort sessions' decode counts + telemetry) before declaring the full success criteria met.

### Max-preset multipass headroom (PAN-165, 2026-10-21)

PAN-157's `Max` override (2 passes + time-varying subtraction) was justified by a harness that started a fresh 2000 ms deadline right before the native decode call, while production anchors that deadline at window receipt and spends part of it on waterfall generation, the optional scoped fast-path decode and the ft8_lib call first. The multipass loop in `pancetta-ft8/src/decoder.rs` now starts end-of-pass subtraction, keeps subtracting (checked per message) and starts another pass only while `DecodeBudget::has_time_for(pass_floor_cost)` holds, where `pass_floor_cost` is the costliest start-to-S1-floor prefix this call has already paid; before, `has_time()` let a pass or a whole busy window's subtraction start with a sliver left and run seconds past the deadline. `eval --effort max --budget-anchor receipt [--qso-partner-hz HZ]` reproduces production's pre-native sequence, writes a `window_timing` summary (and `pair_recovery` on synth-pair) into the scorecard, and `DecodeBudgetReport` now reports `passes_run` plus `multipass-subtract` and `multipass-legacy-deadline` stages. Production logs a `window timing:` line per window on the `decode.budget` debug target with the pre-native breakdown, headroom at the native call and overrun. The before/after record is `research/experiments/2026-10-21-pan165-production-anchored-max-timing.md` with `research/scorecards/pan165-*.json`; the Windows MiniPC rerun is operator-gated.

### Eco-preset fine sync (PAN-158, 2026-10-25)

Task W3.3's per-candidate fine time/frequency refinement (`Ft8Config::fine_sync_enabled`) stays default-off in the library, and `apply_effort_overrides` (`pancetta/src/coordinator/effort.rs`) now turns it on exactly when the resolved preset is `Eco` (literal `Eco`, or `Auto` on `Slow` hardware), the protocol is FT8 and the published budget is 1 ms. It is assigned on every publish, so Standard/Deep/Max, Auto on Moderate/Fast, FT4, and any published budget other than 1 ms all clear it. The predicate reads the published budget, not whether it came from an override: a `[decoder] budget_ms` other than 1 keeps Eco off only until a live effort cycle (`cycle_decode_effort`) publishes Eco's own 1 ms, and an explicit `budget_ms = 1` leaves Eco on. The budget condition exists because W3.3b's win came from the floor-only regime: with a budget-gated rest of the pool, one slow candidate starves the others (hard-200, July: Eco +27 TP, 95% CI [+15, +40]; Standard −23). `fine_sync_enabled` is a `DecoderRebuildKey` field, so entering or leaving the regime rebuilds the live decoder at the next window (callsign carry-over unchanged), while a repeated identical publish adopts without a rebuild; busy-lock and failed-rebuild windows keep the whole previous decoder/budget pair, as for every other override. Fresh evidence on today's decoder: `research/experiments/2026-10-25-pan158-eco-fine-sync.md` with `research/scorecards/pan158-eco-*.json`, a receipt-anchored, ft8_lib-merged A/B on the regenerated synth-clean corpus (merged recovery 296 → 321 of 550, +25 with paired 95% CI [+16, +35], 0 → 0 false decodes, elapsed −24.5%) and a regenerated 1000-WAV noise corpus (0 → 0 false positives and decoded files, elapsed −18.8%). Limits: synthetic AWGN single-signal corpora, not the original hard-200 recordings; one x86 host; no MiniPC, Pi or on-air run; and Eco's 1 ms is a scheduling budget, not an end-to-end latency guarantee, because unconditional floor work is not cancelled mid-candidate.

### FT8 impulse-robust LLR knee (PAN-162, PAN-241, 2026-10-27)

hb-256's per-symbol knee (`Ft8Config::impulse_robust_llr`) stays `None` in the library, and `apply_effort_overrides` (`pancetta/src/coordinator/effort.rs`) now sets it to `FT8_IMPULSE_ROBUST_LLR_KNEE` (6.0) whenever the protocol is FT8, at every preset, tier and budget, and to `None` on FT4 and FT2. It is assigned on every publish, so a protocol switch clears or restores it, and it is a `DecoderRebuildKey` field (`impulse_robust_llr_bits`, because `f64` is not `Eq`), so the switch rebuilds the live decoder at the next window. Evidence: PAN-162's pre-registered storm re-measure returned `candidate-k6` (storm plant k=6 +0.465 dB [+0.308, +0.653], AWGN +0.000 dB, off-air ΔTP +1 on the 60 vendored WAVs), and the native-only production gate it triggered passed in PAN-241: synth-clean recovered 285 → 285 of 550 (paired 95% CI [+0.0, +0.0]), elapsed −4.5%; noise_1000 false positives 5 → 5, noise files decoded 5 → 5, elapsed +14.0%. Record: `research/experiments/2026-10-25-pan162-impulse-llr-storm.md` with `research/scorecards/pan162-*.json`. Revert rule (pre-registered, operator-side): remove the coordinator assignment if the station's hard_200/50 ΔTP is below −2, or the storm-day or hard-1000 paired recall CI is significantly negative. Scope: only decoders built from the published `DecodeWindowConfig` (the live FT8 hot loop) get the knee; `--wav` playback (`coordinator/wav_playback.rs`) builds `Ft8Config::default()` and runs without it. Limits: a synthetic Gaussian-burst plant, not recorded lightning; native decoder only, while production merges ft8_lib output; one x86 host; no MiniPC, Pi, on-air or real-storm-day run. The BICM-ID rescue (off in production) does not carry the knee into its per-iteration metrics.

### Open follow-ups (decoder speed overhaul)

- **BP escalation ladder (S3) escalates in candidate rank order, not by promise** — inert today (`escalation_enabled=false`), but if ever flipped on under real time pressure this could waste a tight budget on an early low-promise candidate while skipping a later near-certain one. Fix is a global collect-sort-escalate restructure per the original design, not yet built.
- **Legacy `BudgetTracker` silently caps the pass loop (PAN-165).** `decode_window_with_ap_scoped_partner_impl` still builds `BudgetTracker::new(2000 + 500 × osd_depth)` anchored at call start and checks it before every pass. It is redundant in production, where the receipt-anchored `DecodeBudget` deadline is never later, but it makes `DecodeBudget::unlimited()` harness runs host-dependent (on a 2-core host it cancelled pass 2 in 16 of 18 synth-pair windows). It is now visible as a `multipass-legacy-deadline` stage; candidate for retirement.
- **Effort budget is not re-seeded by config hot-reload.** `seed_effort_budget` only runs at coordinator startup and tier-probe completion; editing `[decoder]` in a running instance's config file has no live effect (restart required). The live `e`-key TUI control is unaffected — it publishes into the `DecodeWindowConfig` directly. Root cause: `pancetta-config`'s hot-reload file watcher is a documented no-op in this codebase today.
- **Budget/config window atomicity (PAN-164, resolved).** Budget and the effort-conditional `Ft8Config` fields publish as one `DecodeWindowConfig` under one lock; the FT8 hot loop reads it once per window and keeps the whole previous state on contention or a failed rebuild; the budget ceiling now comes from the decoder's own protocol, which also closes the FT4→FT8-on-Max mode-switch tear.

## Audio auto-recovery supervisor (2026-07-11)

Closed `docs/audio-robustness-plan.md`'s remaining design gaps (items 1 and 4 — items 2/3 shipped
earlier in PR #85). The audio thread's `process_audio()` `Err` arm now runs a capped-exponential
backoff (`RecoveryBackoff`, `pancetta/src/coordinator/audio_recovery.rs`: immediate first attempt,
250ms->5s capped thereafter) calling the existing `AudioManager::reopen_devices` primitive with
`force: true` — required because `resolve_reopen_targets` treats an unchanged device selection as a
no-op before `force` is even consulted, so a same-device recovery call with `force: false` would
silently do nothing. A silent-death (wedged-device) watchdog was added to the async relay task's
existing 2-second no-data timeout: instead of only flipping the (already-fixed, PR #85)
`health_audio_alive` reporting flag, it now also sends a synthetic, force-flagged
`AudioReopenRequest` through the SAME `reopen_tx` channel the TUI device picker already uses,
edge-detected via `StaleWatchdog` so a persistently wedged device gets one reopen attempt per stale
episode rather than one every 2s tick. Both new trigger paths ultimately call `reopen_devices` from
inside the audio thread's single-threaded loop, which already serializes every call (operator picker,
Err-arm recovery, watchdog self-trigger) — no new mutex/atomic coordination primitive was needed to
satisfy the design doc's "don't fight the operator's deliberate device switch" risk note. Real RX
drop-rate (`AudioCommShared.dropped_samples`, already incremented in the RT callback — NOT
`AudioManagerStats.underruns`/`.overruns`, confirmed always-zero and dead in this crate) is now
surfaced as a rate-limited `DiagnosticEvent` (at most once per 30s, only when nonzero). Plan:
`docs/superpowers/plans/2026-07-11-audio-auto-recovery.md`. Outstanding: the real unplug/replug
validation is operator-gated hardware time, tracked separately.

## Pre-push hook branch-clobber root cause + fix (2026-07-13)

Six occurrences (2026-07-03 -> 07-12) of a just-pushed branch getting silently hard-reset,
local and remote, to a stale commit within seconds of `git push`. Root-caused via live process
capture during a probe push: `scripts/check.sh` runs as the pre-push hook (`.git/hooks/pre-push`
symlinks to it), and git exports `GIT_DIR` (plus `GIT_WORK_TREE`/`GIT_INDEX_FILE`/`GIT_PREFIX`)
into every hook-spawned process. `GIT_DIR` **overrides** `git -C`-based repo discovery, so
`cargo deny check advisories`'s RustSec advisory-db auto-update — which shells out to
`git -C ~/.cargo/advisory-dbs/<hash> reset --hard && fetch && reset --hard FETCH_HEAD` — ran
those commands against the *pushing repo* instead of the advisory-db checkout, hard-resetting
the branch being pushed (and, mid-push, transferring the moved ref to the remote). Fixed with a
one-line `unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_PREFIX` at the top of `scripts/check.sh`
(before the `cd "$(git rev-parse --show-toplevel)"` that follows) — protects every cargo child
process the hook spawns, not just cargo-deny. Live-verified: two full hook runs including the
advisory-db update produced zero `reset:` reflog entries. **Belt-and-braces (plan Task 2,
pinning cargo-deny to a non-git-CLI fetch mechanism) was investigated and found not applicable:**
cargo-deny 0.19.4 exposes only `-d/--disable-fetch` (which weakens the gate by skipping advisory
freshness entirely, ruled out) — no flag or `deny.toml` key exists to switch the fetch
*mechanism* while keeping it fresh. Plan: `docs/superpowers/plans/2026-07-13-fix-prepush-git-clobber.md`.

## Onboarding Phase 1 — unbreak the clone→run funnel (2026-07-14)

Six independent fixes closing the gap between "clone the repo" and "a running, decoding TUI,"
per `docs/superpowers/specs/2026-07-12-onboarding-world-class-design.md`'s empirical build test
(README's own quickstart commands didn't run as written; a broken saved config permanently
bricked startup with no recovery path). Plan:
`docs/superpowers/plans/2026-07-12-onboarding-phase1-funnel.md`.

- **README/CLAUDE.md doc-truth pass:** clone command now includes `--recursive` (with a fallback
  note for `git submodule update --init`); both run sections use `cargo run --release -p pancetta`
  instead of ambiguous bare forms; Hamlib marked optional-at-runtime; crate counts corrected
  12→14 across README.md and CLAUDE.md (`pancetta-agent`/`pancetta-protocol`/`pancetta-research`
  were undocumented); CI description corrected to match `.github/workflows/ci.yml` reality
  (macOS-only cross-platform lane, `cargo deny` not `cargo audit`).
- **Loud ft8lib-stub fallback:** the pure-Rust decoder fallback (used when the C `ft8_lib`
  submodule isn't built) was silent at every layer. `pancetta-ft8/build.rs`'s stub branch now
  emits two `cargo:warning=` lines at build time; `pancetta/src/coordinator/pipeline.rs` elevates
  its startup log to `warn!` and sends a retained `DiagnosticEvent` (`target: "decode.engine"`,
  `DiagnosticLevel::Warn`, following the `tx.rs:358-380` `emit_diagnostic` construction pattern)
  so the degraded-recall state is visible in the TUI's Shift+D overlay, not just a log line
  nobody reads. Fatal-ness was explicitly ruled out — CI worktrees and research flows build
  without the submodule by design; this is loud, not blocking.
- **Wizard validates + normalizes at the prompt:** `pancetta/src/main.rs` gained
  `normalize_grid` (Maidenhead field/square uppercase, subsquare lowercase),
  `try_set_station_field` (clone-mutate-validate-return, never mutates in place before
  validation passes), and a `StationField` enum. `setup_station`'s callsign/grid prompts now
  loop until valid input or an empty Enter (keep existing value) instead of accepting anything;
  `run_first_time_setup` gained a belt-and-braces validate-before-save check so an invalid
  config can no longer reach disk. Field-level validators in `pancetta-config` (`validate_callsign`
  / `validate_grid_square`) were deliberately left untouched — normalization satisfies them, it
  never loosens them. **Known pre-existing gap, not fixed by this task:** `run_first_time_setup`
  can still return `Ok(Some(new_config))` when its own final validation fails (prints a warning,
  doesn't save, but the invalid config becomes the live in-memory session) — a softer version of
  the silent-invalid-config trap; flagged during review, worth a follow-up.
- **Startup de-brick:** previously, a saved `~/.pancetta/pancetta.toml` that failed to load
  (e.g. hand-edited, or written before the wizard hardening above) permanently exited the
  process — the only recovery was manual file editing. `load_configuration_with_warnings` now
  offers to re-run the setup wizard on load failure, gated by a new pure function
  `offer_wizard_on_load_failure(headless, wav, interactive) -> bool` that reproduces the exact
  same TTY-only gate as the first-run wizard (`!headless && !wav && interactive`, checked via
  `std::io::stdin().is_terminal()`). The gate function only calls the non-blocking `is_terminal()`
  check — no code path can reach a stdin-reading prompt when the gate is false, so headless/
  `--wav`/piped-stdin runs still error out cleanly with zero risk of hanging on stdin that will
  never arrive.
- **Bare `cargo run` disambiguation:** removed `pancetta-audio` from the workspace
  `default-members` list (kept in `members` — still fully buildable/testable via `--workspace`
  or `-p pancetta-audio`). `pancetta-audio` ships its own `[[bin]]` helper that collided with
  the main `pancetta` binary for bare `cargo run`/`cargo build` at the workspace root; CI is
  unaffected since every CI lane already passes explicit `--workspace` flags.
  2026-12-27, PAN-625: the Week 0 latency proof-of-concept binary
  (`pancetta-audio/src/main.rs`, auto-discovered, not an explicit `[[bin]]`)
  is deleted with the rest of the POC, so the reason above lapsed;
  `pancetta-audio` is back in `default-members`. Bare `cargo run`/`cargo build`
  at the root resolve to the `pancetta` binary, which remains the only bin
  among default members.
- **CONTRIBUTING.md truth pass:** replaced fabricated template boilerplate — wrong GitHub org
  (`pancetta-project` → `HagaleTechnologies`), a nonexistent Discord link (repo has
  `has_discussions=false`, so Issues-only), placeholder `[@username]` maintainer list (→
  "Maintained by Hagale Technologies (K5ARH)"), and references to nonexistent
  `CONTRIBUTORS.md`/`./scripts/pre-submit.sh` (→ the real gate, `scripts/check.sh`). Merge
  policy corrected from a fabricated "two approvals required" to the real practice ("PRs are
  reviewed and merged by the maintainer; CI must be green"). License line corrected to the
  project's actual MIT OR Apache-2.0 dual license.

## Onboarding Phase 2 — docs tell the truth (2026-07-14)

Eight tasks closing the gap between "what the docs claim" and "what the code does," per
`docs/superpowers/specs/2026-07-12-onboarding-world-class-design.md` §Phase 2. Plan:
`docs/superpowers/plans/2026-07-13-onboarding-phase2-docs-truth.md`.

- **CONFIG.md `[autonomous]` regen:** the documented schema (`[autonomous_operator]`, a `mode`
  key, `slot_parity_preference`, a top-level `[priority_weights]` with `snr`) never existed in
  code — none of those keys, section name, or nesting matched `AutonomousConfig`
  (`pancetta-config/src/autonomous.rs`). Regenerated from the real struct: `[autonomous]` with
  9 top-level keys, `[autonomous.priorities]` with `signal_strength` (not `snr`). Every value in
  the new doc table was independently cross-checked against `AutonomousConfig::default()` and its
  `#[validate(...)]` ranges during review.
- **RUNBOOK.md truth pass:** fixed the config filename (`pancetta.toml`, not `config.toml`), a
  false "autonomous is config-only, no runtime toggle" claim (the `a`/`Shift+P` keys are live —
  toggle and pause/resume, respectively, confirmed against `tui_runner.rs`), and log paths
  (`~/.pancetta/logs/` plural, `pancetta.log.YYYY-MM-DD` daily-rotated, 14-file retention —
  traced into the vendored `tracing-appender` source to confirm UTC timestamp semantics).
- **FEATURES.md corrections:** removed fabricated hunt/CQ/hybrid autonomous "modes" and a
  nonexistent runtime mode/aggressiveness knob (the operator makes cycle-by-cycle scored
  decisions, no mode concept exists); fixed device-picker key (`d`, not `D` — `D`/Shift+D is the
  diagnostics overlay).
- **`docs/README.md` index:** new file separating curated (maintained, trustworthy) docs from
  working notes (point-in-time design/analysis artifacts, unmaintained) — nothing moved, only
  labeled.
- **`[duplicate_checking]` wired into config (zero behavior change):** the section was documented
  in CONFIG.md but never actually read — the coordinator always built `QsoManagerConfig` with
  `..Default::default()`. New `pancetta-config/src/duplicate_check.rs` module, threaded into
  `pancetta/src/coordinator/qso.rs` following the existing Hound-regions pattern. Config-side
  defaults (`enabled=true, time_window_hours=24, check_frequency=true`) guaranteed identical to
  the pre-existing hard-coded `pancetta_qso::DuplicateCheckConfig::default()` via a cross-crate
  parity test — so a config file without the section behaves byte-identically to the pre-wiring
  binary. `check_band` (defined in `pancetta-qso`, never actually read anywhere) was deliberately
  left out of the exposed schema rather than shipping a dead knob; the coordinator still supplies
  its qso-side default. **Follow-up found, not fixed (out of scope):** `pancetta-qso/src/
  async_database.rs`'s persistent-DB duplicate check hard-codes a 100 Hz frequency filter and
  ignores `check_frequency` entirely, unlike the in-memory check's 50 Hz `check_frequency`-gated
  logic — a real latent bug (an operator setting `check_frequency = false` still gets
  frequency-gated suppression once a QSO ages out of memory into the DB-only path). Docs were
  worded to disclose this discrepancy rather than claim unified behavior.
- **Warn on unknown top-level config sections:** serde silently drops unrecognized TOML keys, so
  a misspelled or obsolete section (the exact `[autonomous_operator]`/`[priority_weights]` ghosts
  this same plan killed from the docs) was invisibly ignored. `pancetta-config/src/loader.rs` now
  sweeps a parsed file's top-level table keys against `Config`'s own schema (derived dynamically
  via `serde_json::to_value(Config::default())`, so the known-set can never drift when a section
  is added) and records a load-warning per stranger, surfaced via the existing `load_warnings`
  mechanism. TOML only this phase (`parse_json` untouched). **Known gap, disclosed not fixed:**
  config hot-reload shares the same `parse_toml` sweep (so it fires and logs), but
  `Config::load_from_file`'s throwaway `ConfigLoader` instance discards its `load_warnings()`, so
  hot-reload's unknown-section warnings reach logs but never the TUI-facing warnings list the way
  startup's `load_default_with_warnings` does — worth a tracked follow-up.
- **`defaults.toml` regenerated from `Config::default()`, drift-tested:** the file is pure
  documentation — the runtime never reads it (`load_embedded_defaults()` returns
  `Config::default()` directly) — and was lying: missing `[autonomous]`/`[decoder]`/`[hound]`/
  `[fox]`/`[tx_placement]` entirely while carrying several TOML sections the plan's own draft
  believed were dead. **Correction during implementation: `[network.web_api]`, `[network.wspr]`,
  `[ui.keyboard]`, `[ui.accessibility]`, `[ui.animations]` are NOT dead** — all five are real,
  live struct fields reachable from `Config`, confirmed by grep and kept in the regenerated
  output rather than deleted per the plan's now-corrected premise. New
  `pancetta-config/tests/defaults_drift.rs` regenerates and drift-tests the file. **Determinism
  fix:** direct `toml::to_string_pretty(&Config::default())` was empirically flaky (a
  `HashMap<String, KeyboardShortcut>` at `ui.keyboard.shortcuts` serializes in randomized
  per-process order) — fixed by routing serialization through `toml::Value` (BTreeMap-backed in
  the pinned `toml` crate version, confirmed against vendored source), test-file-only, no
  `Config` type change. CONFIG.md's billing updated to point at the generated file as the
  complete schema; a pre-existing, unrelated `[ui]` example-block bug (documented `time_format`/
  `target_fps` keys that exist in no Rust struct) was found adjacent to this task's edits and
  cleaned up in the same pass (only `theme` has confirmed runtime effect).
- **Watch-item closed:** Task 1's regenerated CONFIG.md text asserts "startup now warns about
  unknown top-level sections" — true only once the unknown-section-warning task above landed
  later in this same plan; confirmed true by the time of this final gate.

## Onboarding Phase 4 — the five-minute on-air path (2026-07-14)

Eight tasks implementing the operator's clarified goal — **5 minutes measured from build-complete
to on-air**, not from download to decode — per
`docs/superpowers/specs/2026-07-12-onboarding-world-class-design.md` §Phase 4. Plan:
`docs/superpowers/plans/2026-07-13-onboarding-phase4-five-minute-on-air.md`.

- **Wizard rig step:** `run_first_time_setup` (`pancetta/src/main.rs`) gained a skippable
  rig/CAT step reusing the existing `setup_rig`/`setup_ptt`/`setup_frequency` free functions
  already used by `pancetta setup` — no new prompt logic. Prompt defaults to **No** (pressing
  Enter through the whole wizard still produces a decode-only, never-transmits config); the
  closing summary states the rig outcome (model/port/baud/PTT if configured, or a
  `pancetta setup` hint if skipped).
- **`pancetta doctor`:** new subcommand, seven independent checks as `Vec<DoctorCheck>` data
  (`pancetta/src/doctor.rs`) — config, system clock (hand-rolled SNTP client over UDP per
  RFC 4330, no new crate), audio input device, a 2-second audio-level RMS/flat-line capture, the
  `ft8_lib` decoder, rigctld/rig-model reachability, and the git submodule state — each with a
  one-line fix. Must work with NO config file (every config-dependent check degrades to
  `WARN … not configured`, never panics/prompts) and never treats the stub decoder as fatal
  (`hard: false`). `hamlib_model_id` (`coordinator/hamlib.rs`) made `pub` so the bin crate can
  pre-validate a configured model against the same table the rigctld spawner uses.
  (See `docs/DECISIONS/tui.md`'s 2026-07-14 entry for the two TUI-surfacing tasks in this same
  phase: RX input-device fallback badge, rigctld failure surfacing.)
- **`docs/GUIDE.md`:** new task-oriented stranger guide (first 5 minutes, first QSO, how-do-I
  recipes). Every keybinding/config-key/compliance claim independently verified against real
  code during authoring; two real drifts caught and fixed in the guide (not the code): `Shift+M`
  actually cycles FT8→FT4→FT2 (gated behind the off-by-default `ft2` feature), and LoTW upload
  is actually wired (shells out to `tqsl`, config keys `enabled`/`tqsl_path`/`station_location`)
  rather than deferred as earlier drafted.
- **README CLI surface documented + GUIDE.md linked.** Deliberately omits `benchmark` (bare) and
  `test-audio --device`/`--duration` — both still print "not yet implemented" and exit 1;
  documenting them would recreate exactly the kind of dead end this initiative exists to close.
  (Superseded by PAN-334, 2026-11-09: both are gone.)
- **`scripts/five-minute-drill.sh`:** the phase's actual exit criterion — a stopwatch-timed
  acceptance script (wizard → doctor-green → first decode, ≤300s) for the operator to run at the
  rig. Syntax-verified; the real timed run needs the FTdx10 attached (operator-gated,
  meatspace-pending).

**Two real, pre-existing bugs found during Phase 4's verification passes and filed as tracked
issues (correctly left unfixed — out of scope for a docs/observability phase):**
- **#141** — `pancetta config --validate`'s implicit `-v` short flag collides with the global
  `--verbose` flag (both `#[arg(short, long, ...)]`). Panics under `cfg(debug_assertions)`
  (`cargo run`/debug builds) via clap's own schema assert; silent in `--release` since the
  workspace's `[profile.release]` explicitly sets `debug-assertions = false` — confirmed by
  reading the actual clap_builder source and the workspace Cargo.toml, not just inference. Never
  trips on the only build path README's Quick Start documents.
- **#140** — `docs/CONFIG.md`'s `[network.lotw]` example still shows a stale
  `enabled/username/password` schema; the real `LotwUploadConfig` struct is
  `enabled`/`tqsl_path`/`station_location`. Found while cross-verifying GUIDE.md's LoTW recipe.

**Operational note:** mid-Task-7, `/System/Volumes/Data` hit 100% capacity (120Mi free),
discovered while attempting a build. Reclaimed ~38GB via `cargo sweep --maxsize 10GB` across the
main checkout and three idle worktrees (health-panel, onboarding-phase1, onboarding-phase2) per
this repo's disk-hygiene practice — none were mid-build, so this was safe. Back to 22GB free/90%
capacity afterward.

## 2026-07-13 — v0.9.5 release infrastructure (Onboarding Phase 3)

- **Hand-rolled release workflow over cargo-dist.** cargo-dist is alive and
  maintained (v0.32, 2026) and was genuinely considered, but rejected on two
  hard requirements: (1) Windows binaries must build with the MinGW/GNU
  toolchain — MSVC cannot compile ft8_lib's VLAs (ci.yml cross-platform note,
  2026-05-23) and windows-gnu is off cargo-dist's happy path; (2) the release
  gate must run the built binary and fail on `ft8lib_stub` (custom smoke step).
  A ~150-line matrix workflow in the existing ci.yml house style keeps both
  under direct control. Revisit cargo-dist if installers/updaters are wanted.
- Releases are draft-first and tags are operator-gated: the tag push builds
  and uploads; only the operator publishes.
- LICENSE-APACHE was discovered to be a *paraphrase* of the Apache-2.0 text
  (§6 truncated, §9 retitled, appendix garbled); restored verbatim. This also
  fixes GitHub's NOASSERTION license detection.
- GitHub community-profile API `documentation` field hardcodes
  `tree/master/docs` (GitHub-side link generation; no repository setting
  controls it). Not fixable repo-side without creating a decoy `master`
  branch — rejected. Mitigation: repo `homepage` now points at
  `tree/main/docs`.
- Repo-wide K5ARH→N0CALL fixture sweep deferred: ~800 occurrences across ~85
  Rust files, several of which encode callsign *semantics* (near-miss
  K5ARG/K5ARH tests, compound-call bases, CTY prefix expectations) where a
  blind sed changes test meaning. The remote-TX security crate
  (pancetta-agent) was swept now; the rest is its own pass.
- **`pancetta-agent`'s sweep has one PERMANENT, intentional exception:**
  `pancetta-agent/tests/fixtures/tx-arm-grant.vectors.v1.json` still contains
  `K5ARH` in its `operatorCallsign` field. This is a frozen, Ed25519-signed
  cross-repo interop vector (cqdx/pancetta/panino concurred, per the file's
  own `$comment`) — `canonicalBytesHex`/`clientSig` are computed once over
  the exact literal string and re-verified byte-for-byte at test time
  (`tx_arm_grant_vectors.rs`); the same file's own
  `mutated_grant_fails_verification` test proves a blind sed would desync
  the fixture and break verification. Changing it needs cross-repo
  coordination via `dispensa`'s `questions/`/`contracts/` process (per this
  repo's own cross-repo-contracts convention), not a unilateral pancetta
  edit. If a future `grep K5ARH pancetta-agent/` shows exactly this one hit,
  that's expected — not a regression.

## Rubato 3.0 -> 4.0 migration (2026-07-14)

`pancetta-dsp/src/resampler.rs`: migrated off rubato 3.0.0 (dependabot PR #126, deferred because
the raw version bump alone didn't compile). The `Resampler` trait itself is unchanged in 4.0 —
`Adjustable`/`Resizable` are new additive sub-traits pancetta never touches, not a split of the
trait pancetta uses. Two real breaking changes, both confined to this one file:
`Resampler::process()` collapsed `(input_offset: usize, active_channels_mask: Option<&[bool]>)`
into a single `Option<&Indexing>`; `SincInterpolationParameters.f_cutoff` changed from `f32` to
`Option<f32>` (`None` now means "auto-select cutoff", a new 4.0 feature — `Some(0.95)` preserves
the original explicit value). Verified behavior-preserving via a new bit-exact characterization
test (`test_resampler_golden_vector_48k_to_12k`) whose baseline was captured against the live
rubato 3.0.0 code before migrating, then re-asserted unchanged against 4.0.0 — confirmed the
migration is a pure call-site fix with zero numerical impact. Note for future migrations of this
crate: neither `pancetta-research`'s eval harness nor `pancetta`'s `loopback_qso` test exercises
`pancetta-dsp`'s resampler at all (`pancetta-research` uses only `pancetta-dsp`'s PAN-320 decimator, never this resampler;
`loopback_qso` runs entirely at a fixed 12000 Hz), so a dedicated resampler-level regression test
is the only thing that actually catches a resampling regression in this codebase today.

## pancetta-dsp reduced to the receive decimator (2026-12-26, PAN-624)

`pancetta-dsp` now holds only `decimation.rs` (the PAN-320 FIR decimator) and `VERSION`. The async
`DspPipeline`, AGC, IIR and noise filters, ring buffer and the rubato resampler above had no
production caller, and they cost real upgrade work (the rubato 3 to 4 migration). They were
deleted, together with their golden-vector test, the `ft8_pipeline_demo` example, the
`dsp_pipeline` and `audio_buffer` bench groups and every normal dependency of the crate. A golden
hash test (`pancetta/src/coordinator/dsp/tests/fir31_golden_tests.rs`) pins the FIR's output on a
recorded window, so the receive path is bit-identical. Deleting `filter.rs` also left
`audio.processing.bandwidth.filter_type` without a runtime reference, so that never-read key joined
`REMOVED_SETTINGS`.

## General auto-merge for trusted-author PRs (2026-07-18)

Operator asked why a green-CI PR (#155) didn't merge itself — the repo only had auto-merge wired
up for `dependabot[bot]` (`.github/workflows/dependabot-auto-merge.yml`), and `main` had **no
branch protection at all**: no required status checks, no required reviews. That gap matters more
than it looks — `gh pr merge --auto` only waits for whatever branch protection formally marks
"required"; with nothing required, auto-merge can complete before CI even finishes. (The
dependabot workflow's own `classify_breaking_updates` comment blames exactly this for a past
incident, though a dedicated docs entry for it was never actually written here — grep found
nothing under "PR #125" before this entry.)

Two changes, so "auto-merge when checks pass" is actually true, not just intended:
1. **Branch protection added to `main`**: `required_status_checks.contexts = ["CI"]` (the existing
   aggregate job in `ci.yml`, purpose-built as "a single check branch-protection only needs to
   require one name of" per its own comment), `strict: false` (a PR doesn't need to be re-based on
   the latest `main` to merge — this is a low-traffic solo-maintainer repo, not worth the extra
   friction), `enforce_admins: false` (the repo owner can still bypass in an emergency without
   first disabling protection), no required reviews (this repo has no third-party reviewers on the
   normal path; gating happens via the trusted-author check below instead).
2. **New workflow `.github/workflows/auto-merge.yml`**: on `pull_request_target`
   (opened/reopened/synchronize/ready_for_review), calls `gh pr merge --auto --squash` — but ONLY
   when `github.event.pull_request.author_association` is `OWNER`, `MEMBER`, or `COLLABORATOR`
   (mirrors the dependabot workflow's own `github.actor == 'dependabot[bot]'` author-gate pattern).
   This repo is **public**: without the gate, any external contributor's PR would merge itself the
   instant CI turned green, with zero human in the loop. A first-time/outside contributor's PR
   still needs a manual merge even after CI passes. Squash merge matches the repo's actual practice
   (checked via `git show --no-patch --format=%P` on a recent merge commit — single parent, not a
   2-parent merge commit) and the repo's `allow_auto_merge`/`allow_squash_merge` settings were
   already `true` before this change, so no repo-settings change was needed beyond branch
   protection.

**Superseded (2026-09-01):** `auto-merge.yml` is deleted and `dependabot-auto-merge.yml` no longer
calls `gh pr merge --auto` — both native auto-merge paths are retired in favor of Mergify's merge
queue (`.mergify.yml`, new this same change). The trusted-author/breaking-update gating logic this
entry describes is preserved (dependabot's classify/auto-approve/label-breaking steps are
unchanged; the general trusted-author case is now covered by Mergify's own conditions —
`base = main`, `-draft`, `-closed`, thread-resolution, and all three required checks — plus a new
`or: [author = thagale, author = dependabot[bot]]` condition in `.mergify.yml`, added as a
2026-09-01 follow-up fix after this addendum's initial version shipped with no author condition at
all (a live gap: with this repo's ruleset at `required_approving_review_count: 0`, any outside
contributor's green-CI PR would have auto-queued with zero human review). `author = thagale` is
Mergify's closest available primitive to the deleted workflow's `author_association in (OWNER,
MEMBER, COLLABORATOR)` check — Mergify has no direct equivalent of that GitHub-native field (no
built-in role/collaborator lookup), only an exact-login match — and `bypass_actors` is not a
substitute for it: `bypass_actors` governs who may bypass the ruleset entirely, not whether a normal
(non-bypass) PR gets auto-queued by Mergify, so it does nothing to gate this path. Today the human
side of that condition matches the deleted check's practical effect (`gh api
repos/HagaleTechnologies/pancetta/collaborators` lists exactly one collaborator, thagale, admin), but
the mechanism will need revisiting the moment a second trusted collaborator is added — their PRs
won't auto-queue under a single-login condition. `author = dependabot[bot]` is included alongside it
deliberately, not a loophole: a bare `author = thagale` condition (this fix's own first-pass version)
would have silently revoked Dependabot's pre-existing, still-desired auto-queue path for non-breaking
bumps, which `dependabot-auto-merge.yml`'s own classify step already vets (breaking/major bumps are
labeled `needs-review` and excluded regardless of author via the existing `-label = needs-review`
condition) — caught in review before landing. Branch protection (`required_status_checks`) is
unchanged by this addendum.

**Superseded again (2026-09-15):** Mergify's own queue is retired in favor of GitHub's native
`merge_queue` branch-ruleset rule (`Pancetta - Native Merge Queue`, id 23456638, scoped to `main`
only -- the pre-existing "Public - Pancetta" ruleset also covers `release/*`/`releases/*` via
wildcard refs, which GitHub rejects alongside a `merge_queue` rule). `.mergify.yml` is deleted.
`auto-merge-trigger.yml` and `queue-retry-handler.yml` (added in this same cutover, PR #381) now own
admission -- `auto-merge-trigger.yml`'s author allowlist is this addendum's own trusted-author
condition ported onto the native path. **`dependabot-auto-merge.yml` does NOT call `gh pr merge
--auto`** -- it only approves (non-breaking updates) or labels+comments for manual review (breaking
updates); `auto-merge-trigger.yml`'s own allowlist excludes `dependabot[bot]` entirely. A green,
auto-approved Dependabot PR therefore has no automatic merge path at all now -- an operator has to
run `gh pr merge --auto --squash` by hand, same gap already tracked fleet-wide as VAN-710 (vanity's
own Dependabot-admission policy question), not resolved here. The single-collaborator
caveat above (Mergify's `author = thagale` condition needing revisiting once a second trusted
collaborator exists) carries over unchanged to `auto-merge-trigger.yml`'s own allowlist -- same
mechanism, same limitation, different admission path.

### Interrupted native queue recovery (PAN-150, 2026-10-20)

Admission stands down successfully when the native `merge_queue` rule is absent.
Its probe captures the status explicitly, so that behavior does not depend on an
outer Bash conditional suppressing `errexit`. A ruleset read failure still fails
admission, and only a confirmed queue rule permits arming.

A failed merge-group attempt has a different recovery requirement. If the rule
is absent, `queue-retry-handler.yml` fails without arming, consuming the retry
budget, or attaching the handled label. Restore the rule, then rerun the workflow
or redeliver the event. Restoring the rule alone does not schedule recovery.

On second failure, handoff determines pause ownership from the latest label
attachment event after the idempotent label POST. A confirmed human or other
external owner keeps the pause without a handler marker. Unknown ownership
preserves the pause and fails after the disarm checks. For a confirmed
`github-actions[bot]` attachment, handoff preserves any valid bot marker at or
after that attachment, including its original SHA. If readable comment history
contains no such marker, it posts and verifies a new marker before success.
Unreadable provenance or failed publication/readback leaves the event eligible
for rerun. This repairs interrupted handler-owned handoffs without changing the
admission staleness consumer, marker format, or one-retry limit.

Existing orphaned pauses are repaired when an eligible handoff reruns. Historical
attempts already marked handled are not swept automatically. Offline regressions
in `scripts/ci/test-ci-queue-recovery.sh` execute the workflow Bash and jq through
the existing CI test discovery.

PAN-152: the Retry step's fallback, taken when a re-armed head's
`queue-retry-used` label cannot be confirmed, now applies the same ownership
rule. Only once disarm is confirmed and the pause label is visible, and only for
a `github-actions[bot]` attachment, does it post the admission
`queue-needs-human-review sha=` marker and verify that exact comment, so a later
push clears the pause. An external owner keeps the pause with the inert
`no-more-retries` marker. Unknown ownership or an unverified marker fails the
step after the pause is recorded. Pauses already carrying only `no-more-retries`
are not migrated.

Both marker publishers, this fallback and the second-failure handoff, re-read
the latest attachment once the marker comment exists. A maintainer can remove
and re-attach the pause between the ownership read and the comment, and
admission trusts the newest bot marker when it is at or after the latest
attachment. If the attachment changed or is unreadable, the step edits the
marker out (the fallback leaves the inert marker), reads the comment back, and
fails. If that edit cannot be confirmed, or the comment's ID is unknown, the
step only fails and asks for the marker to be removed by hand; a rerun does not
repair it. A fallback pause whose marker was withdrawn stays until removed by
hand. Two races remain open: a re-attachment the timeline does not show yet, and
one within the same second as the comment, because admission compares whole
seconds. Closing them would mean binding the marker to a labeling event in the
admission consumer.

## Partial tables, fatal file-load errors, and an honest `config --validate` (PAN-90, 2026-10-10)

Every documented "just add this block" recipe failed to parse on its own (README's
`[autonomous] enabled = true`, both GUIDE.md GridTracker recipes, CONFIG.md's minimum config):
most config structs had no container-level `#[serde(default)]`, so a table that set one key was
a hard `missing field` error. Worse, the auto-discovery loader swallowed that error, ran on
`Config::default()` (N0CALL), and `pancetta config --validate` printed PASS with exit 0.

- **Partial-table rule.** Every single-instance config struct carries container-level
  `#[serde(default)]` and a `Default` impl. `Config` itself does not (its `Default` mints a random
  `metadata.instance_id`; a file without `[metadata]` must stay `metadata: None`);
  `ConfigMetadata` uses field-level defaults instead. Record types (`[[rig.bookmarks]]`,
  `[[station.antennas]]`, map entries such as `ui.keyboard.shortcuts.<name>`) stay strict.
  Guard: `pancetta-config/tests/partial_tables.rs` parses every table path of
  `Config::default()` as an empty table and requires it to equal the defaults; its two allowlists
  hold at most four entries, each with a reason.
- **Unknown keys at any depth** are load warnings (non-fatal), so a partial table never turns a
  typo into a silent no-op. Detection walks the raw TOML (or the key shape of a raw JSON file)
  against the parsed config serialized to JSON (`ConfigLoader::warn_unknown_keys`, `parse_json`).
- **Fatal file-load errors.** A discovered config *file* that exists but fails to load returns
  `ConfigError::FileLoad { path, .. }`; startup stops (interactive launches get the de-brick
  prompt with the real path). Non-file sources keep warn-and-continue. For a validation failure
  the prompt targets the one discovered file that fails validation on its own, and is not
  offered when no single file can be blamed. The de-brick wizard starts from defaults, so on save
  it always keeps the file it rewrites as `<name>.bak` (or the next free `<name>.bak.N`; created
  exclusively, so a planted symlink or an earlier backup is never followed or overwritten; 0600
  on Unix).
  After the wizard, startup reloads every
  discovered file, so the session starts from what the next start reads (and warns about the
  sections where other files change the wizard's values; the first-run wizard still follows if
  that config has no callsign). If the reload still fails, it warns and runs on the wizard's
  values for this session only.
- **`config --validate` contract.** Loads without any wizard, prints `Config file: <path>` for
  each file read (or the searched directories and "No config file found"), prints warnings, then
  validates. Exit 1 on any load or validation failure. Unknown keys warn but do not fail it.
- **Docs are tested.** `pancetta-config/tests/docs_snippets.rs` loads every fenced ```` ```toml ````
  block and every inline `[section] key = value` span in `README.md` + `docs/*.md` (top level)
  through the real loader; each must load with zero warnings.
- **Search path** deduplicated (keep last occurrence) and documented in `docs/CONFIG.md`.
- `pancetta-config/examples/config.toml` deleted: unreferenced, unparseable, and a duplicate of
  the generated `defaults.toml`.

## In-session clock-skew monitor (PAN-114, 2026-10-10)

`pancetta/src/clock_skew.rs` (SNTP client, thresholds, pure `ClockSkewMonitorCore`),
`pancetta/src/coordinator/clock_monitor.rs` (`spawn_clock_skew_monitor`): before this, the only clock
check was `pancetta doctor`'s one-shot SNTP probe with a 1.0 s threshold, coarser than FT8's ~0.3 s
decode margin (the live capture window spans DT ≈ −0.66…+0.36 s). The SNTP code moved from the
binary-only `doctor.rs` into `pancetta_lib` so the coordinator can use it; doctor imports it back.

- **Cadence.** First probe 30 s after start, then every 30 min. The NTP pool's SNTP client terms
  ([ntppool.org/vendors](https://ntppool.org/vendors)) ask for at most one query per 30 minutes,
  which rules out a fast "re-probe until clear" loop. 30 min of drift at a 50 ppm crystal is
  0.09 s, well below the threshold.
- **Steps.** A `ClockStepDetector` (wall vs monotonic, ≥ 250 ms) on the monitor's 1 s tick detects
  NTP steps and, where the monotonic clock stops in suspend (Linux, macOS), sleep/wake. A step
  clears the warning at once, logs a `clock.step` Warn (at most one per 60 s), and schedules a
  re-check at `max(last_probe + 30 min, step + 30 s)`.
  PAN-358: the monitor no longer has a detector of its own. It reads the coordinator's
  `pancetta_core::SlotClock` each tick and reports that clock's events; a step under 1 s reads
  "under 1 s, slot timing kept" instead of "re-anchored to UTC". The QSO watchdog takes its
  PAN-296 budget resets from the same clock.
- **Surfacing.** Each `clock.skew` / `clock.step` entry goes to the Diagnostics overlay through
  `emit_diagnostic_full` **and** to `tracing` (`clock skew:` / `clock step:`), because headless mode
  drops the TUI bus receiver. An unreachable server logs one Info entry and shows no chip.
- **Gating.** Started in `ApplicationCoordinator::run` only when `!replay_mode()`, so no SNTP query
  leaves a replay (`--wav` returns before it). Not registered with the supervisor: it is advisory
  and must not trigger restart semantics. Aborted after the main loop exits.
- **No config key.** Always on in live sessions; this avoids a new `merge_with` field. Thresholds
  are shared with doctor: `CLOCK_SKEW_WARN_S` (0.3) and `CLOCK_SKEW_FAIL_S` (1.0). Doctor gained a
  WARN tier for 0.3 s ≤ |offset| < 1.0 s; PASS, FAIL and unreachable texts and the exit code are
  unchanged.

## Research-scan PRs land themselves (PAN-172, 2026-10-11)

- Merge groups skip the five Rust lanes only when their non-empty cumulative diff is
  entirely under `research/notes/`. The path allowlist includes `--no-renames`, so moving
  code into the notes directory cannot hide its deletion. Detection fails closed. Other
  groups run every Rust lane, including Cargo Deny advisories; a note cannot repair an
  advisory already present on main.
- `CI` rejects commit trailer lines on PRs whose title starts with `Weekly research scan `.
  The check covers every commit in the PR and rejects both AI attribution and session lines.
- `research-scan-shepherd.yml` runs at 02:17 and 14:17 UTC. It handles only ready, same-repo,
  notes-only scan PRs into main from the existing trusted authors. It uses the review PAT
  only for thread resolution and arming. It has its own concurrency group and checks that
  Auto-Merge Trigger and Queue Retry Handler are quiet before acting, avoiding eviction
  of a pending run in their shared lock. Stuck scans get a PR comment and a maintainer
  issue, and the run stays green. Only unreadable state or a failed change, including a
  report that fails to file, turns the run red, which Main Alert reports (PAN-638).
- The shepherd may clear a handler-attached pause at most twice per head SHA. A pause
  attached by anyone except `github-actions[bot]` remains in force. Exhausting the budget
  produces a report instead of another retry.
- The [routine lifecycle](../routines/pancetta-research-scan.md) is the source for the
  scan-only review policy. Round 1 fixes reasonable findings; rounds 2 and 3 fix P0/P1
  and defer P2 and lower; round 4 and later defer everything without more commits.
  This local override leaves the synced general convergence policy unchanged. The external
  claude.ai routine must receive the documented prompt pointer, daily schedule and Linear
  connector edits before the full lifecycle is operational.

## Network input budgets (PAN-101), 2026-10-14

HTTP response bodies in `pancetta-cqdx`, `pancetta-dx` and the `pancetta pair` client, DX cluster
lines, and relay WebSocket frames are read through a reader that stops at a fixed byte budget, so
none of them is buffered whole before its size is known. This record does not cover the
remote-gateway WebSocket acceptor; its limits are tracked in PAN-99. The budgets are `const`s
beside each client, not config:

- **HTTP bodies.** `pancetta-cqdx` (`client.rs::read_body_capped`) and `pancetta-dx`
  (`body::{bytes_within, text_within, text_prefix}`) read with `Response::chunk()` and stop once the
  budget is passed. A body that is read whole fails when it is over budget, or before reading when
  its declared `Content-Length` is (`CqdxError::ResponseTooLarge`, `DxError::ResponseTooLarge`,
  `PairingError::MalformedResponse` for `pancetta pair`). Two success bodies are read only up to
  their budget and never fail on size: a cqdx `log_qso` 2xx body over 64 KiB is not checked for a
  duplicate marker and counts as logged, and ClubLog's body is read only up to 4 KiB whatever the
  status, with the outcome set by the HTTP status. The cqdx, QRZ Logbook and eQSL error bodies are
  read only up to 4 KiB, so an error message carries at most that much of the body. Budgets: cqdx
  JSON 10 MiB, cqdx `log_qso` 2xx 64 KiB, QRZ XML 64 KiB, QRZ Logbook/eQSL 64 KiB, ClubLog 4 KiB,
  PSKReporter heard-by 1 MiB, `pancetta pair` 64 KiB with a 30 s
  timeout. `pancetta-dx` decodes text the way `Response::text` does (Content-Type charset, BOM
  sniffing).
- **DX cluster.** Telnet lines longer than 4096 bytes (line ending included) are discarded without
  being buffered (`cluster.rs::read_capped_line`). The spot queue holds 1024 and drops new spots when
  full (`DxClusterClient::dropped_spot_count`); the command queue holds 64. The WebSocket branch
  refuses messages over 4096 bytes.
- **Relay WebSocket.** `RealWsConn` sets tungstenite's `max_message_size` and `max_frame_size` to
  relay.v1's `MAX_FRAME_BYTES` (65536), so a larger frame is refused from its header and the session
  closes, the same outcome `parse_frame` already produced.

Rule: do not call `.text()`, `.bytes()` or `.json()` on a `reqwest::Response` in these crates, and
do not dial or accept a WebSocket without a `WebSocketConfig` sized to its protocol. The
remote-gateway acceptor does not follow this rule yet (PAN-99).

## Release workflow pins and token scope (PAN-106, 2026-10-14)

- **Pins.** `.github/workflows/release.yml` pins every action to a full commit SHA, with the
  version in a trailing comment. `dtolnay/rust-toolchain` follows its `stable` branch at a pinned
  SHA (the commit `stable` resolved to when pinned), so a toolchain-action update is an explicit
  pin bump. `supply-chain.yml` still pins an older `dtolnay/rust-toolchain` commit; aligning the
  two is a follow-up.
- **Token.** The workflow-level token is `contents: read`. Only the `release` job, which runs
  `gh release create`, declares `contents: write`; `build` inherits read-only. Both checkouts set
  `persist-credentials: false`; the `ft8_lib` submodule is public and fetches anonymously.
- **Rule.** Add new actions to `release.yml` SHA-pinned, and do not give `build` any write scope.
  The `Supply Chain` pin check only covers newly added `uses:` lines, so it does not catch an
  existing ref being left mutable.
- **Deferred.** Artifact attestation and signing (it needs `id-token: write` and
  `attestations: write` on `build`, so it gets its own decision), and pinning plus permission
  scoping for `demo-assets.yml`, `docs.yml`, `dependabot-auto-merge.yml` and `ci.yml`.

## Semgrep skip visibility and local-ruleset fallback (PAN-107, 2026-10-18)

- `semgrep.yml` is three jobs: `semgrep/mode` reads `SEMGREP_APP_TOKEN` in a
  step and exports `mode=platform|local`; `semgrep/ci` runs only in platform
  mode; `semgrep/local-ruleset` runs a secret-free scan of the vendored
  `.semgrep/secrets.yaml` (`p/secrets`, digest in `.semgrep/README.md`)
  otherwise. A token-absent run therefore reports `semgrep/ci` as natively
  skipped (grey), never green-for-nothing.
- The `secrets` context is not allowed in a job-level `if:` (actionlint errors;
  GitHub fails the workflow) — the decider-job shape is the workaround, same
  producer/consumer idiom as `codex-clean`/`wait-for-codex.yml`.
- Rules: refresh `.semgrep/secrets.yaml` only by PR with the digest updated;
  don't add other packs without re-checking they are clean on `main` (the
  `rust`/`github-actions`/`ci` packs fire 136 accepted-state findings today).
- Do not add an `environment:` block with a branch policy to these jobs: a
  `merge_group` ref (`gh-readonly-queue/main/...`) would miss the policy,
  empty the token, and silently shift merge-queue runs to the local ruleset
  (the `harbor` trap recorded in the pool's backlog-grooming notes).
- Deferred: provisioning `SEMGREP_APP_TOKEN` as a Dependabot secret (CAT-307
  follow-up; after that, Dependabot PRs get platform scans automatically), and
  the same PAN-107 fix in the sibling repos (cqdx/panino/widdershins/coppa).

## WAV recording is opt-in (PAN-125, 2026-10-19)

- `[audio.recording] auto_record` (default `false`) gates both WAV writers:
  the DSP decode-window recorder (`dsp.rs`, `WavRecorder`) and the one-shot
  `raw_48khz_diagnostic.wav` capture in the audio relay (`audio.rs`). One
  function, `resolve_wav_recording`, decides for both. `--replay` and
  `--no-audio` refuse even when enabled (replay joins the `replay_mode()`
  list; closes GH #265).
- `directory` is honored, and pancetta expands a leading `~` itself: the
  config loader never expands `~` inside values (`loader.rs` tests). Empty
  means `~/.pancetta/recordings`.
- PAN-125 kept `~/Documents/Pancetta/Recordings` as the default. Corpus
  stations set `directory` to `~/.pancetta/recordings` for offload. PAN-376
  made an omitted directory use the station's data directory.
- The cap stays a hardcoded 10 GB. The other `[audio.recording]` keys stay
  unread. Restart-required like every non-live key — including across DSP
  supervisor restarts, because the running config snapshot is patched only
  for security fields.

## Timed raw 48 kHz capture (PAN-393, 2026-11-10)

PAN-320's decimation A/B needs raw, undecimated windows from real bands.
`[audio.recording] raw_capture_minutes` (default 0, off) cuts the capture
stream into one WAV per FT8 slot for that many minutes after start. Code:
`pancetta/src/coordinator/raw_capture.rs`; the DSP worker feeds it.

1. **Gate.** Key 0 first (silent), then the PAN-125 recording decision
   (`WavRecording::Enabled`; info line otherwise), then the capture rate
   (48000 Hz only; warn line otherwise). `max_length_minutes` was not
   reused: its default of 60 would have turned capture on for everyone.
2. **Rate and channels.** The configured `input_channels` at 48 kHz,
   16-bit. No resampling.
3. **FT8 only.** Slots are fixed at 15 s. FT4/FT2 abandon the slot in
   progress and pause capture with one line per transition; FT4 boundaries
   fall on half seconds the name cannot carry.
4. **Placement.** The hook runs on the DSP thread after the dial and mode
   flush guards, so their flushes abandon the raw slot and the band label
   is the DSP's reference dial. The mono extraction became a `Cow` so the
   interleaved batch stays borrowable; the decoder sees the same values.
5. **Per-slot anchoring.** Each slot's span start (boundary minus the
   window lead) is located in the batch whose wall-clock range contains it,
   then the slot takes exactly 720,000 frames. Slots are anchored one by
   one, so sound-card drift never accumulates; adjacent files may overlap
   or leave a gap of a few milliseconds.
6. **Continuity.** A slot whose wall-clock and sample positions part by
   more than 250 ms is abandoned (dropped batches, stalls, device reopens,
   clock jumps). Span starts only increase, so a backward clock step never
   overwrites a file. Residual: a gap under 250 ms is not detected.
   PAN-477: the cutter's batch wall time is read from the shared `SlotClock`; this drift check
   stays because the clock compares wall against monotonic time and cannot see audio gaps.
7. **Window and restarts.** The start time is a `OnceLock` on
   `DecodePipelineHandles`, which every DSP supervisor restart reuses, so
   a restart neither extends nor restarts the capture. A partial first
   slot is skipped.
8. **Writer thread.** `sync_channel(2)` plus `try_send`; a full queue drops
   the slot with a warning at most once per 60 s. Files are written as
   `.part` and renamed; stale `.part` files are removed at open. Dropping
   the handle joins the thread, so queued slots are written first.
9. **Dead air.** Skipped by the 12 kHz recorder's peak rule.
10. **Name.** `raw48_<YYYYMMDD>_<HHMMSS>[_<band>][_tx].wav` at the slot
    boundary. The 12 kHz files carry the emit time (boundary + 12.5 to 14 s),
    so the docs give the pairing rule.
11. **TX marker.** A per-batch latch over the shared `last_ptt_on_ms` /
    `last_ptt_off_ms` stamps: a check made only at completion misses TX in
    back-to-back slots when the DSP runs late. Residual: manual TUI PTT does
    not stamp those atomics, so it is not marked; a TX-worker key-down
    refused before RF still marks its slot (the safe direction).
12. **Cap.** 2 GiB of top-level `*.wav` in `raw48/`, rescanned at open.
    Before each write, if the next file would pass it, capture stops with
    one warning and writes nothing more this run. Nothing in `raw48/` is
    ever deleted; the 12 kHz recorder's cap and eviction only see top-level
    files, so `raw48/` is outside them.
13. **Logging.** Every operator-facing line is built by one function in
    `raw_capture.rs` and pinned by a unit test.
14. **Off is unchanged.** With the key at 0 the DSP holds no capture; the
    hot path gains only the `Cow` and one `bool`.

Measured sizes: 2,880,044 bytes per stereo slot, 1,440,044 per mono slot;
30 minutes is 120 files, about 346 MB in stereo (the ticket's 690 MB
estimate was double); 2 GiB holds 745 stereo files (186 minutes). Stub
audio only paces close to real time with `input_channels = 1` and
`buffer_size = 4096`, which the end-to-end tests use.

## Atomic decode-window publish (PAN-471, 2026-11-24)

`WavRecorder::write_window` (`pancetta/src/coordinator/dsp.rs`) used to
create `ft8_<ts>[_<band>].wav` under its final name and finalize it last, so
the corpus offload could move a half-written file and lose the window. It
now follows the raw48 writer (PAN-393 item 8).

1. **Name.** The part is the full final name plus `.part`
   (`ft8_<ts>[_<band>].wav.part`), as in raw48. Finished names are unchanged.
2. **Cleanup scope.** `WavRecorder::open` removes top-level regular files
   named `ft8_*.wav.part` only. This folder also holds
   `raw_48khz_diagnostic.wav`, `raw48/` (which cleans its own parts) and
   operator files, so the raw48 rule (`*.wav.part`) would be too wide.
3. **Every error path removes the part.** A failed create, sample write,
   finalize or rename deletes the part, counts nothing and logs one line,
   `WAV recorder: cannot write <name>: <error>`. Before, a finalize failure
   left a truncated file under the final name.
4. **Accounting untouched.** `dir_size`, `delete_oldest` and `remeasure`
   already count only `*.wav`, and raw48 shares `dir_size`. The start-up
   cleanup stops uncounted part bytes from piling up across crashes.
5. **Size read before the rename.** The offload may move the file the
   instant it appears, so the byte count comes from the part.
6. **Sample write errors propagate.** They were ignored and a broken file
   was still published; now the part is dropped. hound only fails an i16
   sample on I/O, so a healthy disk sees no change.

`raw_48khz_diagnostic.wav` (`pancetta/src/coordinator/audio.rs`) is still
written in place, once per start; it is not an `ft8_*` file.

## `--replay` feed waits for the QSO history seed (PAN-42, 2026-10-21)

- `run()` starts the replay feeder (`start_pipeline()`) before the QSO
  component, and both `start_*` calls return once their task is spawned.
  Under `--replay` the QSO task rebuilds a `:memory:` index from the whole
  `qsos.adi` and seeds worked/DX-Hunter/display history before its receiver
  loop, so on a large logbook decodes queued unread (or were aborted by
  replay's self-shutdown). Deferred from PR #293 round 6.
- Fix: `ApplicationCoordinator::qso_consumer_ready` (`watch<bool>`). The QSO
  task's `replay::QsoConsumerReadyGuard` stores `true` immediately before
  the receiver loop, or on drop (startup error, panic, abort), so a dead
  QSO task never hangs a replay. The feeder's `wait_for_qso_consumer` waits
  for it, polling shutdown every 100 ms, then does its slot-boundary
  pre-roll.
- Rejected: reordering `run()` or awaiting the seed in
  `start_qso_component()` (that is also the supervisor's restart path), and
  seeding off the receiver loop (early decodes would be scored without
  history, so results would still depend on logbook size). No timeout cap,
  for the same reason. The flag is never reset, so a Qso restart does not
  re-gate a running feed.
- Live mode is unchanged: live audio cannot be held back. A slow live index
  rebuild can likewise delay the first live decodes; that is a separate gap.

## Exact Rust toolchain pin (PAN-56, 2026-10-21)

- **Pin.** `rust-toolchain.toml` sets an exact `channel` (`1.98.0`, shipped in PR #447), never
  `stable`. rustup's `cargo`/`rustc` proxies read that file on every invocation, ahead of the
  user's default and of whatever toolchain a CI action installed, so a fresh clone, every CI lane
  and a Catalyst cloud run build with the same compiler.
- **Install steps match the pin.** Every `dtolnay/rust-toolchain` step in `ci.yml` (5),
  `docs.yml`, `demo-assets.yml` and `release.yml` uses SHA `686976e1…` (`# stable`) with
  `toolchain: 1.98.0`. Without that input the action installs the floating stable its `@rev`
  names, which the override then ignores: each job downloaded a second toolchain (~8.5 s) and
  `Swatinem/rust-cache` hashed both versions into its key, so the cache missed after every
  upstream stable release.
- **Version rule.** Match the Catalyst runner image: "1.98.0 matches the Catalyst runner image, so
  cloud runs don't download a second toolchain" (`rust-toolchain.toml`). manta MAN-36 instead
  pins whatever `stable` resolved to when its pin landed; do not copy manta's rule here.
- **Bump procedure.** Change `rust-toolchain.toml`'s `channel` and every `toolchain:` input in
  `.github/workflows/` together, in their own PR; `grep -rn 'toolchain: 1\.98\.0'
  .github/workflows/` lists the inputs (`supply-chain.yml`'s step has none yet). `ci.yml`'s
  `changes` filter and `docs.yml`'s push filter both list `rust-toolchain.toml`, so the Rust
  lanes and the docs build re-run on the bump. A missed input still builds with the pinned
  compiler; it only brings the second download back. The `toolchain: 1.88.0` input in
  `workspace-check` is the registry MSRV of `pancetta-core` and `pancetta-ft8` (PAN-468). It is
  not part of a 1.98 bump and moves only with their `rust-version`;
  `scripts/ci/test-ci-msrv.sh` fails if the two disagree.
- **Rejected.** Floating `stable`: on 2026-10-14 stale local stables (1.94.1, 1.96.1) on macOS 27
  emitted proc-macro dylibs that dyld refused to load. A `scripts/check-rust-toolchain-pin.sh`
  guard like manta's: CI run logs already show the override putting 1.98.0 behind every `cargo`
  call, and the one incident was on local machines a CI guard cannot see. `mise` or another
  cross-language manager: the repo is Rust/cargo only.
- **PAN-106 follow-up status.** This closes the `dtolnay/rust-toolchain` pinning in `ci.yml`,
  `docs.yml` and `demo-assets.yml`. Still deferred: pinning their other actions
  (`actions/checkout`, `Swatinem/rust-cache`), permission scoping for those files and
  `dependabot-auto-merge.yml`, and moving `supply-chain.yml`'s `dtolnay/rust-toolchain` pin
  (`4360b525…`, 2026-08-05) to `686976e1…`.

## Codex gate auto-resolve re-checks the head per thread (PAN-254, 2026-11-01)

- `compute-verdict` in `wait-for-codex.yml` reads `repos/$REPO/pulls/$PR`
  `.head.sha` at the top of every auto-resolve iteration, before the thread's
  `compare` call. A head that differs from the captured `HEAD_SHA` prints one
  `::notice::… mid-loop -- stopping auto-resolve here.` and `break`s, so no later
  thread gets a reply or a resolve. A failed lookup prints a `::warning::` and
  carries on with the captured head, the same fail-open stance as
  `freshness-check`; the next iteration checks again. `freshness-check` still
  runs once before the loop. Both messages are ported verbatim from propagation
  `f8e1243`, so the two files stay diffable. Two lines differ from upstream on
  purpose. The lookup is `LIVE_HEAD_SHA=$(gh api …) || LIVE_HEAD_SHA=""`, not
  upstream's `$(gh api … || echo "")`: on an HTTP error `gh api` still prints
  the JSON error body on stdout, even with `--jq`, so upstream's form reads a
  404 or 502 as a moved head and stops instead of failing open. The loop also
  reads a captured `resolvable_tsv` string through `<<<`, not a pipe from jq:
  with the pipe, `break` hit SIGPIPE (exit 141) under `pipefail` once the TSV
  outgrew the 64 KiB pipe buffer, which failed the step after
  `outcome=success` was written.
- `outcome=success` is written before the loop, so a stop changes no outcome:
  the check-run for the old head is still concluded, and threads left
  unresolved are baseline threads for the new head's own response run.
- Residual window: a push that lands after a thread's check can still let that
  one thread resolve with a reply naming the old head. GitHub has no
  compare-and-set on thread mutations, so a second check before the reply would
  only narrow the window, not close it; not added.
- Offline test: `scripts/ci/test-ci-codex-auto-resolve-head.sh` runs the real
  step body against a mock `gh` (head moves mid-loop, before the first thread,
  never, every lookup failing with a JSON error body, and a head move with 100
  long-path threads; PAN-637 cut it from 160 so the thread JSON stays under
  the argument limit described below). `research-scan-tests` in `ci.yml` picks it
  up by glob. The workflow runs on `issue_comment` from main's copy, so a PR
  cannot exercise its own change to this step.
- Not ported: the other hunk of `f8e1243`, a retry on the request-marker POST
  in the request job. It is a different failure and needs its own ticket and
  test.
- Known gap, not changed here: `freshness-check`'s own retry loop keeps the
  last error body in `CURRENT_HEAD_SHA` after 3 failed lookups, so it marks the
  run stale instead of failing open as its warning says. Same root cause as the
  upstream lookup above; it needs its own ticket and test.

## Dependabot pass-through publishes the required Codex check (PAN-249, 2026-11-01)

PR #399 renamed `wait-for-codex.yml`'s producer job to `Codex review request (producer)` so its
native check-run never shares the name of the managed check, `Codex review clean (gate before
expensive downstream jobs)`. Before the rename, a job skipped by its `if:` published a native
`skipped` check-run under the required name, and Dependabot PRs #353 and #376 merged that way.
After it, the producer's `github.actor != 'dependabot[bot]'` exclusion meant nothing wrote the
managed check for a Dependabot PR. Run 40276929857 (Dependabot PR #525) shows every job skipped,
and ruleset 18627441 kept waiting for the context.

The exclusion's premise was that GitHub withholds Actions secrets from Dependabot runs. GitHub's
[Dependabot on Actions troubleshooting reference](https://docs.github.com/en/code-security/reference/supply-chain-security/troubleshoot-dependabot/dependabot-on-actions)
limits that to `push`, `pull_request`, `pull_request_review` and `pull_request_review_comment`,
and names `pull_request_target` as the way around it. Its one `pull_request_target` exception, a
base ref that Dependabot created, cannot apply here because the producer only runs for PRs into
`main`. Pancetta's own runs for PR #525 agree. CI
run 40276931889 (`pull_request`) logged `Secret source: Dependabot` with `Contents: read`. The
Dependabot Auto-Merge run 40276929798 (`pull_request_target`, same actor) logged
`Secret source: Actions` with `Contents: write` and `PullRequests: write`. The round-8 claim on
PR #399 that the App-token mint fails for Dependabot was a review comment and was never
reproduced in a run.

Decision. The producer admits every non-draft `pull_request_target` event, Dependabot included.
It mints the `hagale-agent` token in the main-only `codex-review` environment, as for any PR.
`create-check` classifies an event as a Dependabot update only when the actor is
`dependabot[bot]`, the PR author is `dependabot[bot]`, and the head repository is this
repository. For that event it upserts the managed check as `completed`/`success` with the run's
numeric `external_id`, and the `Request a review` step skips. A maintainer's push to a
Dependabot branch has a human actor, so it gets an ordinary Codex round. A re-run keeps the
original `github.actor`, so re-running a Dependabot-triggered producer run passes through again,
even if a Codex reply has since failed the check. That follows the bypass policy, and a re-run
needs write access. The check has one
writer, the App, so `codex-review-response` can still find and PATCH it if a later Codex reply
reports findings. The pass-through applies no `codex-clean:<sha12>` label. That is why `ci.yml`'s
`codex-clean` label gate keeps its Dependabot exclusion: polling for a label nobody applies would
wait out its timeout on every Dependabot rebase.

Rejected. A `workflow_run` relay off a `pull_request` no-op: the existing event already has
Actions secrets, the relay's own secret access for a Dependabot-originated chain is unproven
(pancetta's `workflow_run` runs carry `actor: dependabot[bot]`), and it needs separate PR-head
resolution because a `workflow_run`'s `github.sha` is the default-branch tip. A second writer
using `github.token`: `hagale-agent` cannot PATCH a check another app created, so a later Codex
round would post a duplicate. Naming the producer after the managed check: that restores the
native-plus-managed duplicate PR #399 removed.

This is not a secret-free path, and it does not merge Dependabot PRs automatically.
`auto-merge-trigger.yml` still admits only its author allowlist; admission is the separate
policy question in [General auto-merge for trusted-author PRs](#general-auto-merge-for-trusted-author-prs-2026-07-18).
Catalyst automation may still post `@codex review` on a Dependabot PR, and the response job
handles that reply as for any PR.

Evidence status:

- Verified offline here. `scripts/ci/test-ci-codex-gate-dependabot.sh` evaluates the shipped
  `if:` and `env:` expressions and runs the shipped `create-check` script against a stub `gh`.
  It covers admission, the three-part classification, the POST and PATCH writes, the
  `Request a review` skip, stale-head gating and `ci.yml`'s exclusion. Against the pre-PAN-249
  workflow it fails the admission, classification and completed-success cases.
- Sibling evidence. Coppa's producer, with no Dependabot exclusion, minted `hagale-agent` in its
  `codex-review` environment for Dependabot runs 40302227401 and 40302291006, and both heads
  carry a `completed`/`success` managed check. Propagation merged the same design as PRO-18.
- Awaiting rollout. No Dependabot run in pancetta has yet executed a job in the `codex-review`
  environment. On the first Dependabot PR after merge, check the producer's `Set up job` log
  for `Secret source: Actions`, confirm the current PR head carries one `hagale-agent`-owned
  managed check with the producer's numeric run ID, and confirm `Request a review` skipped. If
  the mint fails, the failsafe job tries its own mint and then `github.token` to publish a red
  `Codex review request setup failed` check. A failure caused by missing secrets would also fail
  the failsafe's mint, and `hagale-agent` cannot PATCH the resulting `github.token` check, so
  only a new head clears it. Diagnose that failure before trying another design.

Cross-repo scope: pancetta only. The workflow interface is unchanged, so no `dispensa` contract
applies; `dispensa` was not available to scan from the implementing session. Credenza's template
was not inspected.

## Codex gate keeps P0 and P1 findings open (PAN-637, 2026-12-25)

Before this change `compute-verdict` in `wait-for-codex.yml` never read a review
comment's body, so it could not tell a P1 finding from a P2. On a new push an
unresolved P1 thread counted as baseline, the head got the `codex-clean:<sha12>`
label, and the auto-resolve loop replied "Auto-resolved" and resolved the P1
thread itself when its file had changed. A P1 on a file the push did not touch
stayed open, but the gate was still green. Credenza's shared gate closed the same
hole on 2026-12-06 (commit `a622cc0`, HAG-124) after vanity#593 merged an unfixed
P1 this way. Pancetta is public and cannot call credenza's workflow, so this is a
hand-port of that commit's verdict step.

- Which threads block. Every unresolved thread that Codex
  (`chatgpt-codex-connector`) started and whose severity is P0, P1 or unreadable.
  Baseline membership, replies and whether the push touched the file do not
  matter. Threads a person started stay ignored, as before.
- Severity. The first match of `P<digits> Badge` in the thread's first comment,
  case-sensitive. A number of 1 or less, or no match, is high severity. That
  follows the convergence policy's "When genuinely unsure, treat it as P1"
  (`2026-08-07-pr-review-convergence-policy.md`). The query reads the first
  comment through `firstComment: comments(first: 1) { nodes { body } }`.
- Verdict. A new `high_severity_open` list fails the round with one
  `::error::Open P0/P1 (or unreadable-severity) Codex finding in <path> (thread
  <id>) -- resolve the thread on purpose, then push a commit or re-request Codex
  review.` line per thread, and applies no clean label. The branch runs after the
  "new" and "restated" checks, so a P1 Codex raised this round still reports as
  new, and before the rerun check, so a P1 on a rerun prints this message.
- Never auto-resolved. `resolvable` drops every thread `high_severity_safe`
  matches. The name follows credenza: it is true for the threads that must not be
  resolved automatically, and the def carries a comment saying so. P2 and P3
  threads keep the PAN-254 behaviour, including its per-thread head check.
- Unblocking. A person resolves the P0 or P1 thread, then pushes a commit or
  posts a new `@codex review`. A resolved thread no longer counts, on a genuine
  push or on a bare re-request.
- Truncation and compact JSON, on purpose. Each first-comment body is cut to
  200 characters where the step accumulates thread pages; Codex puts the badge in
  the first 20. The accumulated thread list reaches jq as one `--argjson`
  argument, which Linux caps at 128 KiB. With full bodies the step failed at
  about 80 threads. That line now also writes compact JSON (`jq -c`), so the
  limit sits near 250 threads with one comment each and 165 with three, against
  about 300 and 140 before this change, and well above the 56 Codex threads on
  pancetta's busiest PR. If the step does fail, `Update the check-run` still
  concludes the check as failure. Rewriting the `--argjson` plumbing is out of
  scope.
- Path sanitising. CR and LF in a thread's path become spaces on the new error
  line, so a file name cannot start a new runner command. The older warnings that
  print `$path` are unchanged.
- Offline test. `scripts/ci/test-ci-codex-severity-gate.sh` runs the real step
  body against a mock `gh` whose thread page returns the first-comment body only
  when the query asks for it. Its 20 cases cover P0, P1, no badge, a null body, a
  lowercase badge, P2, P3, P10, the first of two badges, an untouched file, a
  maintainer reply, P1 beside P2, a rerun, a person's resolve, a human thread, a
  new P1, a newline in a path, 150 threads with 1,100-byte bodies and 220
  threads that fit only as compact JSON. Against the
  pre-PAN-637 workflow its first case fails: the P1 round passed and was
  auto-resolved. `research-scan-tests` in `ci.yml` picks it up by glob. The
  workflow runs on `issue_comment` from main's copy, so the PR that adds this
  cannot exercise it live.
- Provenance. Credenza's text was not readable from the implementing session,
  so the jq bodies and the message are this repository's. The names `severity`,
  `high_severity_safe` and `high_severity_open` match credenza so the two files
  stay comparable.
- Out of scope: who may apply the clean label, request-comment provenance, the
  App-created check (HAG-161), the generic check-run title "Codex raised new
  concerns", and the same gap in the sibling repositories' inlined copies.

## macOS microphone identity: embedded Info.plist and responsibility relaunch (PAN-264, 2026-11-04)

The macOS binary embeds `net.hagale.pancetta` and its microphone usage description in
`__TEXT,__info_plist`. Live station launches and doctor inspect the responsible
process before creating the Tokio runtime. An app launcher keeps its grant.
An already self-responsible process stays in place. Other launchers, including
ssh and ssh-created tmux, cause one disclaimed posix_spawn.

Both private libSystem symbols are loaded through dlsym. Missing symbols, failed
lookups, missing usage description and spawn errors retain the old behavior.
`PANCETTA_MACOS_RELAUNCH=0` also retains it. A child-only environment marker is
removed before threads start and prevents relaunch loops.

The thin parent forwards TERM/HUP through an async-signal-safe handler, ignores
INT/QUIT after spawning, and waits for the child. Signals are blocked across
spawn; SETSIGDEF resets INT/QUIT/TERM/HUP/PIPE and SETSIGMASK clears the child's
mask. Failed spawns restore the parent's handlers and original mask.
Normal exit codes pass through. INT, TERM, HUP, KILL and PIPE are re-raised;
other child signals map to 128 + signal to avoid a second crash report.

Only a self-responsible live station waits for AVFoundation authorization.
It requests once when undetermined, polls every two seconds and reminds every
ten minutes. Denied and restricted states wait with actionable instructions.
Ctrl-C and SIGTERM stop the wait. Doctor never requests authorization explicitly.
No-audio and recorded input paths never relaunch or wait.

SETEXEC would remove the parent, but the station probe verified spawn, not
SETEXEC. An app wrapper and Developer ID signing are separate work. Ad hoc
signatures tie permission to one binary; upgrades may need approval again.
The Mac matrix M1-M8 remains unrun, including the unbundled prompt and capture
during fast user switching. README capability status records that limit.

Sources: the PAN-264 sophon probe; LLDB's PosixSpawnResponsible.h;
Chromium's base/process/launch_mac.cc; Apple TN3127, "Inside Code Signing:
Requirements"; Apple's "Requesting authorization for media capture on macOS";
launchd.plist(5). Operator recovery steps are in docs/RUNBOOK.md.

## Supported-rig table (PAN-271, 2026-11-08)

`pancetta_hamlib::SUPPORTED_RIGS` (`pancetta-hamlib/src/models.rs`) is the one
rig table. The coordinator's `rigctld` spawner (`hamlib_model_id`),
`pancetta doctor`, the TUI rig picker's model check (`model_recognized`, which
accepts or rejects a typed name) and `docs/SUPPORTED_RIGS.md` all read it.
The page is generated by `render_supported_rigs_markdown` and drift-tested by
`supported_rigs_doc_is_current`, the KEYBINDINGS pattern; regenerate with
`PANCETTA_REGEN_DOCS=1 cargo test -p pancetta-hamlib supported_rigs_doc_is_current`.
IC-7300 and IC-705 lead the page; the rest sort by manufacturer and model.

The old coordinator `match` sent seven names to another radio's backend. They
were corrected against upstream Hamlib `include/hamlib/riglist.h` (master,
2026-11-08): FT-991 1035, FT-891 1036, FT-710 1049, FTdx101MP 1044, TS-590S
2031, TS-590SG 2037, TS-890S 2041. `hamlib_ids_match_upstream_riglist` pins
every entry's number, so a new rig fails the test until its author checks
upstream. The dead `RigModelType::hamlib_id()` and `RigModelRegistry`, a second
ID and alias list with no callers, were removed.

A rig capability (CAT, audio, TX) becomes `Tested` only when the repository
records a hardware test, and the entry must name that record in `evidence`
(`tested_requires_evidence`). Today only the FTdx10 is tested.

## Cargo features: hamlib always built, encoder in every pancetta-ft8 build (PAN-331, 2026-11-09)

The `pancetta` crate no longer has a `pancetta-hamlib` feature; the
dependency is mandatory. The hamlib-off build had been broken since at least
GitHub #270 (20 errors then, 77 by PAN-331) because no CI lane built it, and
the default and release builds already included hamlib. Repairing it would
have kept a second build of the TX-safety code (the PAN-115 hard mute takes a
`pancetta_hamlib::Vfo`) that nothing ships. PAN-321 removed CI's separate station
`--no-default-features` check because PAN-334 removed `metrics` and the
crate's default feature list is empty. The examples build covers the same
configuration today. If station defaults gain features, restore separate
no-default coverage. The opt-in `ft2` cfg arms are still built
by no CI lane. Replay mode still starts no Hamlib, so the "no Hamlib route"
paths remain.

`pancetta-ft8` compiles `encoder.rs` and `modulator.rs` in every build.
`transmit` gates only `transmit.rs`, the audio/PTT transmitter, with its
`cpal`/`serialport`/`tokio` stack. Before, the default build (the one manta
uses) compiled out the A7 templates, cross-sequence A7 and the GFSK
subtraction reference, so turning those flags on silently did nothing, and
`ap.rs` carried a private copy of `pack28`. There is no opt-out `encode`
feature: a cfg-gated module forces a cfg at every caller, which is how
`ap.rs` got its copy. Gate only device stacks. The cost is about 56 KB on the
`decode_cycle` binary and no new crate. `ap.rs` now calls
`encoder::pack28` and the fallible `encoder::try_packgrid`.

`serde` stays an opt-in feature. The encoder and modulator derives moved to
`#[cfg_attr(feature = "serde", ...)]` like every other derive in the crate,
and `transmit` enables `serde`.

CI's consolidated `workspace-check` job runs the default-feature (standalone) pancetta-ft8
tests with `cargo nextest run --profile ci -p pancetta-ft8` and their doctests with
`cargo test -p pancetta-ft8 --doc` (PAN-513), and checks `--no-default-features`; the `transmit`
configuration of every pancetta-ft8 test still runs in `workspace-tests`'
`--features transmit` nextest run (PAN-314). The default-features test build had been
broken by `examples/snr_calibration.rs` (it imports `Ft8Encoder`) without
anyone noticing, because workspace feature unification turns on
`pancetta-ft8/transmit` for every workspace build. `scripts/check.sh` now
checks `-p pancetta-ft8 --all-targets` on its own for the same reason.

Not done here: 16 `pancetta-ft8/tests/` files keep their `transmit` cfg
gates (whole-file or per-test) although the encoder and modulator they use
are no longer gated. Removing them touches 16 more files, which would take
this pull request past the 40-file limit. Those tests still run in
`workspace-tests`' `--features transmit` run, but the standalone default-features
test invocation skips them. The gate removals are in commit `ceff2c0` on the
PAN-331 branch.

## Every listed CLI flag does something (PAN-334, 2026-11-09)

Every flag and subcommand `pancetta --help` lists either works or is gone.

- **`--log-format json`** is built from tracing-subscriber's JSON formatter.
  `init_logging` keeps one text `Option` and one JSON `Option` layer per sink
  (the formatters are different types), and exactly one is `Some`. The log file
  and, with `--headless`, the console write one JSON object per line:
  `timestamp`, `level`, `target`, `threadId`, `fields` (with `message` and the
  event's other fields) and, inside a span, `span` and `spans`. The message
  stays in `fields.message`; flattening would drop the `fields` object and let
  an event field called `level` or `target` repeat a top-level key. Headless
  JSON goes to stderr, so stdout keeps only command output (the `--wav` decode
  lines, the gain-sweep report); journald and launchd capture both streams.
  Headless text stays on stdout and byte-identical. With a JSON console the
  plain `WARNING:` copy of each config-load warning is not printed, because the
  `warn!` already appears as JSON. The panic hook still chains Rust's default
  hook, so a crash prints its plain message after the JSON `panic` event.
- **Metrics are removed** (Tony, 2026-11-07): `--metrics`, `--metrics-port`,
  `init_metrics`, the coordinator's metrics fields and parameters, the
  `metrics` and `metrics-exporter-prometheus` dependencies, and the `metrics`,
  `prometheus` and `tracing-json` features. The exporter was behind an
  off-by-default feature and nothing recorded a metric, so the flags bound
  nothing.
- **`run` is a plain alias** of the bare command. `--callsign`, `--frequency`
  and `--power` were never read; a callsign override would let one process
  identify as a call that differs from its upload accounts, and `--frequency`
  had no config key (the dial is rig state from CAT).
- **`test-audio` lists devices** with or without `--list`. `--device` and
  `--duration` are gone: a capture test would need a PAN-264 macOS relaunch
  decision, and `pancetta doctor` already checks the input level.
- **`benchmark` is gone.** `benchmark-decode` and `cargo bench` cover it.
  `benchmark-decode --format` accepts only `text` and `json`.
- **Run-only flags are rejected elsewhere.** `--audio-device`, `--no-audio`,
  `--wav`, `--replay` and `--test-tx` are `global`, so every subcommand's
  `--help` lists them; `receiving_service_flag_on_subcommand` in `main()` exits
  2 when one is given to a subcommand other than `run`, before the macOS
  responsibility relaunch. `--test-tx-offset` without `--test-tx` exits 2
  from `test_tx_offset_without_test_tx` in `main()`, which runs after clap
  propagates globals; clap's `requires` checks each command level before
  propagation and so rejected `pancetta --test-tx X run --test-tx-offset 900`.
  The gain-sweep guard keeps its own message.
- **Follow-up, not done here:** `--config` on subcommands that never read it
  (`info`, `test-audio`, `benchmark-decode`, `export`, `import`, `setup`).
  `setup` always writes `~/.pancetta/pancetta.toml`, so honouring `--config`
  there needs its own design, and rejecting `--config` elsewhere would break
  shell aliases that pass it to every command.

`pancetta/tests/cli_surface.rs` checks every help screen (found from the live
`--help` output, so a new subcommand is covered), the removed flags' exit 2,
the guard, and both JSON sinks.

## Stable decoder API guard (PAN-380, 2026-11-10)

- **What is stable.** The union of two lists: the cycle API manta calls
  (`CycleDecoder::new`, `CycleDecoder::decode_cycle`, `decode_cycle`,
  `ft8lib_is_available`; dispensa ADR-0017, still `Proposed`) and the window
  API the dispensa Q-0085 answer names (`Ft8Decoder::new(Ft8Config)`,
  `decode_window`). Pinning only one would leave either the ticket or manta's
  real calls unguarded. `pancetta-ft8/README.md` § Stable API and
  compatibility policy is the list consumers read.
- **Only named fields.** Four `DecodedMessage` fields (`text`, `snr_db`,
  `frequency_offset`, `time_offset`) and two `Ft8Config` fields
  (`sample_rate`, `protocol`) are stable. Every other field stays free to
  change, as Q-0085 ("Stable API, and only this") and ADR-0017 say.
- **Hand-written compile-time guard, not `cargo public-api`.**
  `pancetta-ft8/tests/stable_api_guard.rs` coerces each pinned function to
  its fn-pointer type, so drift is an E0308 naming the item, and it runs in
  `workspace-check` (PAN-321 folded the old `ft8-tests` runs into it) and
  `workspace-tests` on the pinned 1.98.0.
  `cargo public-api` needs a nightly toolchain, a tool build and a pinned
  tool-to-nightly pairing, which the PAN-56 single-toolchain rule argues
  against. `readme_lists_every_pinned_item` keeps the guard and the README
  list in step.
- **`Ft8Config` stays exhaustive.** `#[non_exhaustive]` would forbid
  `Ft8Config { sample_rate, protocol, ..Ft8Config::default() }` from outside
  the crate, so the guard's struct literal fails (E0639) if it is added.
- **`trybuild` rejected.** Proving the guard fails would need a dev-dependency
  to show what CI already shows by failing to compile; validation repeats the
  mutations by hand.

## Windows compiled on every code PR (PAN-286, 2026-11-10)

Before this change only `release.yml` compiled Windows, on a `v*` tag, though
Windows 11 is the maintainer's station platform.

- **Leg and target.** `cross-platform-check` in `.github/workflows/ci.yml` has
  a `windows-latest` leg that checks `x86_64-pc-windows-gnu`, with the same
  runner, toolchain pin, ft8_lib submodule guard and MinGW `gcc --version`
  assert as `release.yml`. MSVC stays out: it cannot compile the VLAs in
  `vendor/ft8_lib/ft8/decode.c` (C2057).
- **Check command.** `cargo check --target x86_64-pc-windows-gnu --workspace
  --exclude pancetta-research --all-targets --features transmit`, the crate
  scope Linux tests. `--all-targets` also compiles `cfg(test)`, `tests/`,
  examples and benches, where three of today's five Windows-only warnings live.
- **Gating.** `cross-platform-check` is in the `CI` aggregator's `needs`, so a
  red Windows leg fails the required `CI` check. `needs` cannot pick one matrix
  leg, so the macOS leg is gating too; a flaky macOS runner now blocks a merge
  until it is re-run. On `push` and `merge_group` the job is `skipped`, which
  the aggregator ignores.
- **Not done.** No tests run on Windows: a bare `cargo test` on
  `windows-latest` uses the MSVC host, and a gnu test run is unverified. No
  `-D warnings`, because the Windows-only warnings would fail it.
- **Follow-ups, not done here:** the `code` path filter misses `.h` files,
  `.gitmodules` and the ft8_lib submodule; `deny.toml` lists
  `x86_64-pc-windows-msvc`, not `-gnu`; `actions/checkout@v7` and
  `Swatinem/rust-cache@v2` in this job stay unpinned (PAN-106).

`scripts/ci/test-ci-windows-lane.sh`, run by the `research-scan-tests` job,
pins the Windows leg, the `ci.needs` entry, the guards and the macOS-only
microphone test. Since PAN-516 it also pins the two macOS test-target checks.

## DX-cluster reconnect backoff (PAN-288), 2026-11-10

A dropped DX-cluster connection reconnects with capped backoff instead of
spinning the worker on a closed spot channel.

- **The loop lives in `pancetta-dx`.** `DxClusterClient::run_until_shutdown`
  connects, forwards spots, and reconnects on one reused client (`connect()`
  replaces the channels and keeps the dedup map and dropped-spot counter). A
  session ends when `receive_spot()` returns `None`, which covers every way the
  reader stops; `status()` is not used because it stays `Connected` after a
  reader panic. The loop cannot hand the retry to the supervisor: a DxCluster
  task that returns `Ok(())` is not restarted, and an `Err` gets only 5
  restarts per 10 minutes. The shutdown flag is checked at least once a second.
- **Backoff.** Base `reconnect_delay_seconds.max(1)` s, doubled after each
  retry, capped at 10 × base (30, 60, 120, 240, 300, 300 s at the default), no
  jitter. A failed first connect uses the same schedule, so a cluster that is
  down at startup is retried. The delay resets to the base only after a session
  that lasted at least 60 s, so a server that accepts and closes at once is not
  retried at the minimum delay forever.
- **Config.** The worker reads `[network.dx_cluster.connection]`
  `reconnect_delay_seconds` and `timeout_seconds` (clamped to at least 1 s),
  both defaulting to the 30 s it hard-coded before, and always sets
  `auto_reconnect`. `reconnect_attempts`, `auto_connect` and
  `keepalive_interval_seconds` stay unread; `reconnect_attempts` is not a
  give-up limit, because giving up would end spots for the session silently.
- **Time tokens.** `parse_cluster_time` strips the `Z`, requires exactly four
  ASCII digits, and only then reads the hour and minute, so a multibyte
  character cannot land a slice mid-character (the old `&time_str[0..4]` slice
  panicked the reader). `parse_dx_spot` rejects a last token that ends in `Z`
  and is not ASCII, so that line falls through to `ClusterMessage::Raw`.
  ASCII-malformed tokens (`2560Z`, `BUZZ`) keep the `Utc::now()` fallback so
  real lines with odd trailing fields are not dropped.
- **Not done here:** half-open TCP detection (`keepalive_interval_seconds`),
  rotating through `servers`, surviving a non-UTF-8 line without a reconnect,
  and a "reconnecting" state in the TUI.

## Configured rig data mode (PAN-276)

`rig.mode` remains the waveform protocol. Optional `rig.data_mode` is the exact
CAT token, restricted to PKTUSB, PKTLSB, USB and LSB. Width defaults to Hamlib's
0. These settings require restart and remain absent in shipped defaults.

The rigctld client owns mode application because a bus-level mode sender could
interleave with a QSY and miss hidden command reconnects. Managed transactions
serialize VFO changes, frequency changes and keying. Readiness belongs to the
prepared connection generation, and a new socket cannot reuse old confirmation.
A key-down is never replayed after a managed connection fails. PTT-off remains
available regardless of readiness.

Split preparation must establish the transmitting VFO, apply the mode to both
required VFOs and restore the receive VFO. Unconfirmed split state, rejected mode
or failed restoration leaves TX inhibited. The coordinator adds an independent
readiness cause and never changes operator TX policy to recover it. Mock and
socket tests are container evidence; FTdx10 hardware qualification remains pending.

## Opt-in FIR decimation, resets and timing (PAN-320)

`[audio] decimation_antialias_filter` (default `false`, restart required,
not live-applied by the config watcher) swaps the 48 kHz receive path's
every-fourth-sample subsampling for the `pancetta-dsp` 31-tap unity-gain FIR.
The FIR runs only at 48 kHz; a `true` flag at any other supported rate logs
`DSP: decimation_antialias_filter applies only at 48000Hz; using subsample at
<rate>Hz` and keeps subsampling, because the taps are designed for that one
rate. The startup line names the selected path (`subsample` or `fir31`).

Two decisions worth remembering:

- **The decimation stage resets with every destructive buffer flush, and
  only then.** Gain/capture-epoch changes (both sites), dial changes, mode
  changes and forward clock jumps run `destructive_capture_flush`, which
  clears the buffer, the waterfall cursor and the stage's history/phase in
  one action. Ordinary overlap retention between windows does not reset:
  draining the front of the buffer is not a discontinuity. Clearing the
  buffer without the stage reset would splice pre-flush filter history onto
  post-flush audio.
- **The FIR's group delay is compensated at the window anchor, not the
  scheduler.** The causal filter's newest output reflects input 15 samples
  (312.5 µs) in the past, so `boundary_anchored_slice` receives
  `now − 15/48000 s` as the buffer's effective end; the slot scheduler,
  the emit trigger and discontinuity detection stay on the real clock.

The shipped default stays `false` until the recorded station A/B (quiet,
busy, TX-desense raw48 captures) shows the FIR decoding strictly more
merged messages — a tie keeps subsample regardless of SNR. The pending
record and the decision rule live in `docs/measurements/PAN-320-decimation.md`.

## Service liveness and field diagnostics (PAN-335, 2026-11-12)

The Linux user service uses Type=notify and a 60-second watchdog. Readiness
requires owner-published audio, DSP and decoder initialization, live rig-loop
readiness or disabled rig control, and completed coordinator startup. Task
spawn success is insufficient. Notification follows completed health passes;
no independent heartbeat task may hide a stalled monitor. Shutdown suppresses
further readiness and watchdog notifications and publishes STOPPING after READY.

The unit uses SIGTERM on expiry, KillMode=mixed and a 45-second stop budget so
the existing PTT-off drain can retain managed rigctld during cleanup. A fully
wedged process may still need forced termination. Restart reloads autonomous
enablement from configuration; the emergency halt remains in memory only.
Real systemd restart and macOS TCC qualification remain pending. The
[runbook](../RUNBOOK.md#linux-service-readiness-and-watchdog-recovery) records a
receive-only qualification procedure and the physical-unkey limitation.

Doctor adds separate network, log-disk and microphone-permission results.
Enabled cqdx and DX-cluster probes share a three-second deadline; failures are
advisory. Disk queries use the actual log volume and user-available blocks,
following an existing ancestor without creating a directory. Below 100 MiB
warns and below 10 MiB fails. Known macOS denial or restriction fails
independently of capture; unresolved authorization warns. No permission prompt
is requested. These checks preserve the existing report's failure exit policy.

## PAN-302: live operational allowlist

Validated reloads patch only changed allowlisted fields. Autonomous decision
policy is refreshed without rebuilding the operator, so CQ bookkeeping and
spectral history survive. File permission is independent of runtime intent:
a headless station started disabled can later enable through the file, while
an operator pause survives reload and component restart. The typed readiness
notice reports config permission without muting manual TX.

The late cap is a last-instant refusal limit, published under the PTT gate;
lead time and self-parity are captured for each new scheduling attempt.
Receive presets already read the effective snapshot at band crossings and
must not write CAT on save. Hardware binding, protection, identity and
stateful autonomous helper settings remain restart-only. See CONFIG.md's
explicit allowlist; section-wide reload would change values that running
components still latch.

## PAN-303: remove configuration without runtime consumers

Removed `network.wspr`, `network.web_api`, `network.proxy`, `network.tls`,
`network.rate_limiting`, `network.dx_cluster.alerts`, `ui.keyboard`, and
`ui.accessibility.sound_feedback`. Existing TOML and JSON configs still load
with one warning per removed section. Use `[alerts]` for decode alerts and
the documented TUI keymap for keys. The separate TUI config also drops
`refresh_rate`, `max_messages`, `show_waterfall`, `time_format`, and
`frequency_format`; the live renderer already uses its own cadence and format.

Superseded by PAN-410. The serialized-key consumer test checks leaf-name
references outside the config crate and tests. It is a lexical floor, not proof that a setting runs.
Its 204 explicit waivers (203 since PAN-387 started reading
`ui.accessibility.high_contrast`) record existing schema debt and references hidden
by the conservative cutoff at each source file's first `#[cfg(test)]`.
The waiver ceiling cannot grow. Remaining settings need separate consumer
or removal work; optional values absent from defaults and user map entries
are outside this test's enumeration.

## Release build provenance and pre-release marking (PAN-308, 2026-11-13)

The release workflow's build job now holds `id-token: write` and
`attestations: write` alongside `contents: read`. Only the tag-gated
build-provenance step uses the attestation scopes; workflow-dispatch dry runs
do not attest. This executes PAN-106's recorded attestation deferral and
narrows its rule to no build write scope beyond the attestation pair.
The release job retains `contents: write` for draft creation.

Release CI overrides Cargo profiles with debug=1, strip=none and
split-debuginfo=off. Post-link splitting produces separate ELF/PE `.debug`
assets or a macOS dSYM tarball before the binary is packaged.
`Cargo.toml` and local build profiles stay unchanged. The first tagged run
must check symbol sizes and native macOS/Windows extraction.
`SHA256SUMS` lists platform archives only, excluding dSYM tarballs;
per-archive checksum sidecars remain available.

Tags with a SemVer pre-release suffix create GitHub pre-release drafts and
receive a release-candidate notice. They require a real, matching CHANGELOG
section; there is no Unreleased fallback. The operator still publishes the
draft. macOS signing and notarization remain PAN-265.

## Registry packaging for pancetta-ft8 and pancetta-core (PAN-384, 2026-11-17)

- **Per-crate `publish = true`.** `pancetta-core` and `pancetta-ft8` opt in
  on their own switch, and `[workspace.package] publish` stays `false`.
  Eleven crates inherit the workspace flag, so flipping it would make the
  TUI, hamlib and the station binary publishable by accident.
  `only_core_and_ft8_are_publishable` pins the set.
- **`pancetta-core` publishes with `pancetta-ft8`.** `DecodedMessage::slot_parity`
  is a public field of a `pancetta-core` type, and the encoder and message
  modules call core's callsign, grid and token helpers. Dropping the
  dependency would change a public field and duplicate validators the rest
  of the workspace shares. Tony's command is
  `cargo publish -p pancetta-core -p pancetta-ft8`, not `-p pancetta-ft8`
  alone.
- **Vendored ft8_lib through an `include` whitelist, no `build.rs` fetch.**
  The C that `build.rs` compiles is about 0.2 MB, and the package is about
  1.1 MB (it also carries the 360 KB `basicft8/live_now.wav` that
  `src/tier_probe.rs` embeds since PAN-369). A fetch would add a network dependency and a checksum to maintain,
  and docs.rs builds have no network. The whitelist fails closed: a new
  large file in the submodule cannot slip in, and the unlicensed WSJT-X
  files under `vendor/ft8_lib/ft4_ft8_public/` stay out of an
  `MIT OR Apache-2.0` package.
- **The packaging guard keys on `Cargo.toml.orig`.** cargo writes it into
  every packaged crate, including one built outside any git repository,
  where `.cargo_vcs_info.json` is absent. A git checkout never has it, so
  git-tag consumers such as manta keep the stub fallback. A packaged
  `pancetta-ft8` without `vendor/ft8_lib` now fails its build script, so
  `cargo publish` verification refuses it instead of shipping the stub.
- **`pancetta-core` has its own version, starting at 0.9.7.** Ten commits
  changed `pancetta-core` after the `v0.9.6` tag, so publishing today's tree
  as 0.9.6 would put a 0.9.6 on the registry that differs from the git tag.
  `pancetta-ft8` requires `version = "0.9.7"`, and
  `registry_metadata_is_complete` keeps that requirement equal to core's
  version.
- **License expression stays `MIT OR Apache-2.0`.** The bundled ft8_lib
  (MIT) and kissfft (BSD-3-Clause) texts ship in the crate's
  `THIRD-PARTY-NOTICES.md` and the README names them. `libz-sys`,
  `libgit2-sys` and `openssl-src` handle bundled C the same way.
- **`rust-version = "1.88"` with `#![deny(clippy::incompatible_msrv)]`.** Both
  libraries compile with 1.88.0 on the current lockfile. The deny makes CI's
  existing clippy step fail on any std API newer than 1.88 in the crates' own
  source. Without it, such a use would only warn. PAN-315 later set every
  workspace member to the workspace `rust-version` 1.98; these two crates are
  its only exception, named in `scripts/ci/test-dependency-policy.py`. Since
  PAN-468, `workspace-check` also builds both crates on 1.88.0; see the
  PAN-468 section.
- **README links pin the release tag.** A published README cannot change,
  and a `blob/main` link would drift away from the published version. The
  links use `blob/pancetta-ft8-v<version>/`, the version test updates them at
  every bump, and the runbook cuts the tag before the publish.
- **The packaging check is a step in `workspace-check`, not a new job.**
  `test-ci-cargo-coverage.sh` pins the set of jobs with a rust-cache and the
  `ci` aggregator's `needs`. A step inherits the job's submodule checkout,
  toolchain pin and cache.
- **Size limit 10,000,000 bytes.** That is under the crates.io limit whether
  it means 10 MB or 10 MiB. The package is about 0.78 MB, so the gate only
  catches real mistakes, such as test WAVs slipping into the whitelist.
- **The `cty.dat` gate.** `pancetta-core`'s DXCC tables are generated from
  the AD1C BigCTY `cty.dat`, whose terms the repository records only as
  "free for amateur use". A person must confirm the redistribution terms
  before the publish (PAN-425, an open owner decision). If the terms forbid it, the
  fallback is to move the DXCC modules out of `pancetta-core` into a crate
  that stays unpublished; `pancetta-ft8` does not use them.

## Separate data directories and the instance lock (PAN-376, 2026-11-18)

A global `--data-dir <DIR>` flag moves all station state out of
`~/.pancetta`. A live station locks `<data-dir>/pancetta.lock`, so two
stations cannot share one logbook. Without the flag the data directory
is still `~/.pancetta`.

1. Flag only, `global = true`, `value_name = "DIR"`. There is no
   `PANCETTA_DATA_DIR` variable. The ticket names the flag, the macOS
   responsibility relaunch forwards argv unchanged, and a service unit
   puts the flag in its command line.
2. The default is unchanged. `pancetta_core::data_dir` keeps the resolved
   flag in a process-wide `OnceLock`, set only when the flag is given.
   Without it, `try_current()` returns `<home>/.pancetta` (home from
   `dirs::home_dir()`, then `$HOME`) and `current()` adds the old
   `./.pancetta` fallback. Each resolver keeps its old no-home behaviour.
   A process-wide value replaces one process-global input (`HOME`) with
   another that defaults to the same value, so it reaches the TUI's static
   path functions and `MessageExchange::new` without a new argument
   through every `ApplicationCoordinator::new` call site.
3. With `--data-dir` and no `--config`, config discovery searches only the
   data directory, plus embedded defaults and `PANCETTA_*` overrides. This
   applies at startup, on reload, in de-brick recovery and in
   `config --validate`. Merging the usual five places would let a 40 m
   station silently read the 20 m station's `~/.pancetta/pancetta.toml`.
   With `--config`, the file is read as before.
4. An explicit config value still wins over the data directory for
   `key_dir`, `audit_log_path`, `[audio.recording] directory` and
   `adif_backup_directory`. `~` inside a config value still expands
   against the home directory. With recording enabled, an omitted or empty
   directory uses `<data-dir>/recordings`.
5. `Config::write_secure_atomic*` re-hardens the process data directory to
   0700 on Unix, as it did for `~/.pancetta` alone. A custom directory
   holds the same secrets.
6. The lock is `pancetta.lock` plus `pancetta.pid`. `File::try_lock` takes
   an OS lock that the station holds for the whole of `async_main`, and
   the pid goes into a sibling file through `Config::write_secure_atomic`
   right after the lock is taken. Windows locks are mandatory, so a
   refused process cannot read the locked file; it reads the sibling.
   `pancetta.lock` is never deleted, because deleting a lock file lets two
   processes lock different inodes. There is no pid-liveness probe: the
   OS releases the lock on exit or crash, and the next station overwrites
   the stale pid. A refused process that races the holder's first
   milliseconds may print the previous pid or `pid unknown`; that is
   accepted.
7. Only a live station takes the lock: no subcommand or `run`, without
   `--wav` or `--replay`. It is taken in `async_main` after the
   `import-confirmations` early return and before `init_logging`, so a
   refused process writes nothing to the running station's log and the
   TUI never takes the terminal. `main()` resolves and stores the flag
   before `responsibility::prepare`, in memory only, so a bad value fails
   like other flag errors before any macOS relaunch. `import` beside a
   running station is PAN-214's tested behaviour, and replay never writes
   the logbook. `import` keeps the per-write `qsos.adi.lock` and never
   takes the instance lock, which settles the question PAN-204 raised.
8. The coordinator's `pancetta_home_override` stays a test-only home.
   `coordinator::data_dir_for(home_override)` returns `<home>/.pancetta`
   under it, else the process data directory, so the 30 or so test sites
   that set it need no change. The worked-call filter now honours the
   override too.
9. Unit tests never set the `OnceLock`. Only dedicated integration-test
   binaries with exactly one `#[test]` set it, so threaded `cargo test`
   and per-process nextest runs both stay correct.
10. When `--data-dir` was given, the `config --validate` setup hint and the
    `identity` pair hint print `pancetta --data-dir <D> ...`, so a copied
    command acts on the same station.
11. `pancetta-agent` stays free of workspace-crate dependencies.
    `default_audit_path()` becomes `audit_path_in(data_dir)` and callers
    pass `pancetta_core::data_dir::current()`.

Out of scope: keeping two stations off one rig, audio device or listener
port; moving data between directories; Windows and macOS qualification of
the lock and paths (CI compiles both, Linux CI runs the tests).

## Build identity and shell completions (PAN-377, 2026-11-18)

- `--version` and `-V` print `pancetta <semver> (<sha> <UTC date> <target>)`; `info` and the startup log show those fields. The SHA comes from git, the date from `SOURCE_DATE_EPOCH` or build time, and the target from Cargo. A malformed epoch fails the build to avoid publishing an identity with a false date. No `-dirty` suffix is used because the release gate checks the exact commit instead.
- The build script watches existing git `HEAD`, `refs/heads`, `packed-refs` and `reftable` paths. Missing watched paths make Cargo rebuild on every invocation. A HEAD move rebuilt `pancetta` once in 1m27s on the 32-core research container. Git location environment overrides are removed so a hook or outer command cannot redirect discovery away from the compiled sources.
- Wire versions, user agents and cache keys retain bare semver. The generated zsh completion script is not checked in. It follows clap's live command tree, including global flags as `--help` lists them, and uses first-sentence descriptions. Only zsh is supported. Completions return before logging and config startup; broken pipes are tolerated.
- No `vergen`, `clap_complete` or `clap_mangen` dependency is needed. The release gate `scripts/check-build-identity.sh` verifies the binary's identity against the checked-out commit and matrix target.

## Bash and PowerShell completions (PAN-620, 2026-12-27)

- The prebuilt binaries target Raspberry Pi OS and Debian (bash) and Windows 11 (PowerShell), so `pancetta completions` now also accepts `bash` and `powershell`. PAN-377's design carries over: each script is generated at run time from `Cli::command()`, nothing is checked in or shipped in release archives, no dependency is added (`clap_complete` stays out), the command returns before logging, config and the macOS relaunch, and a closed stdout exits 0. A new subcommand or flag appears in all three scripts with nothing to update.
- Values keep `zsh` first: `[possible values: zsh, bash, powershell]`. The PowerShell variant is pinned with `#[value(name = "powershell")]`, because clap's kebab-case default accepted `power-shell` and refused `powershell`.
- bash candidates are words only, since readline cannot show descriptions. One function per visible command path walks the words the prelude rebuilds from `COMP_WORDS`: value-taking options skip their value (an optional value only when the next word is not a flag, as clap reads it), a subcommand name hands over to its child, and `--opt=value` works whether or not `COMP_WORDBREAKS` splits it. Word lists match by literal prefix in a `_pancetta_words` helper rather than `compgen -W`, because `compgen -W` expands each word again (`a'b` came back as `ab`). File, directory and command hints use `compgen -A`; anything else falls back to filenames through `complete -o default`. No `-o nosort`, because macOS bash 3.2 rejects it.
- PAN-660 (2026-12-28): readline splits an unquoted argument at `:`, `=`, `@`, `<` and `>` and passes each break character, or a run of them, as its own `COMP_WORDS` piece. The prelude joins a piece made only of those characters to its neighbours when no whitespace separates them. Readline replaces only the text after the last break (`$2`), and bash keeps a breaking `@` in that text, so the prefix stripped from each candidate is the joined word up to the last break, without that break when it is an `@`; at a trailing break it is the whole word. The prefix comes from the pieces, not from `$2`: `$2` stops at the cursor while `COMP_WORDS` holds the whole word, so with Tab inside a word a `$2`-based prefix strips nothing and the option text is inserted twice. The class is fixed rather than read from the live `COMP_WORDBREAKS`, which would need whitespace and quotes removed and would tie the rule to each user's shell setup. In a `[[ ]]` pattern `<` and `>` need backslashes; bare, they are a syntax error that the `bash -n` test catches. Known trade-off: an unquoted `<` or `>` is a redirection, so `pancetta doctor>out --j` now joins `doctor>out` into one word and offers no flag, where before it completed `--json`. Skipping redirections in the walker would fix both that and `pancetta > out.txt doctor --j`; it was left for a follow-up.
- PAN-663 (2026-12-29): the Bash prelude skips unquoted shell redirect operators and their target words before command traversal. Thus `doctor>out --j` and `> out.txt doctor --j` offer `--json`; `--config a>b.toml doctor --j` still does too. Quoted or escaped angle characters remain ordinary argument text. The existing replacement rules for `:`, `=`, `@` and mid-word argument fragments still apply.
- PowerShell uses `Register-ArgumentCompleter -Native` and walks `$commandAst` to the deepest matching command, so it runs on Windows PowerShell 5.1 and PowerShell 7+ without PSReadLine-only APIs. Flags and subcommands carry the same first-sentence descriptions as zsh as tooltips (a missing description falls back to the name, because `CompletionResult` refuses an empty tooltip). Strings are single-quoted with `'` doubled, and any non-ASCII character becomes a `[char]` code: Windows PowerShell 5.1 reads a profile without a BOM in the ANSI code page, where UTF-8 bytes 0x91 and 0x92 decode as curly quotes that end a PowerShell string.
- The README and `pancetta completions --help` tell PowerShell users to add `pancetta completions powershell | Out-String | Invoke-Expression` to `$PROFILE` with `Add-Content`, not to append the script with `>>`: in Windows PowerShell 5.1 `>>` writes UTF-16LE into whatever encoding the profile already has, and fails when the profile folder does not exist yet. The script is ASCII, so the OEM code page 5.1 decodes native output with reads it unchanged.
- Unit tests check both generators against the live tree and a toy tree. In CI, `cli_surface` sources the bash script and drives `_pancetta`. With `PANCETTA_REQUIRE_BASH=1`, a missing bash fails the test. PowerShell CI coverage uses assertions on the generated script text. fish is still refused.

## Build profile notice (PAN-588, 2026-12-25)

- A development build decodes about 30 % slower, so it completes fewer decode trials inside the wall-clock budget. The live station had been started by hand from one. `pancetta/build.rs` now emits Cargo's `PROFILE` as `PANCETTA_BUILD_PROFILE`, and `pancetta::build_profile` reads it: `debug` is a development build, anything else (release, release-fast, bench, and the release workflow's `CARGO_PROFILE_RELEASE_DEBUG=1`) is not. A release profile with `debug-assertions = true` still reports `release`; the operator chose that.
- A development build logs one `WARN` in `async_main`, beside the startup line, so subcommands write it to the log file too. It is not repeated in the 60 s health log. `pancetta info` prints `Build profile:` for both builds; `--version` stays as PAN-377 pinned it.
- The relay sets `PipelineHealth.development_build`; the TUI reads that typed flag, never `cfg!`, because every `cargo test` is a development build. `pancetta-tui/src/readiness.rs` owns the wording (`DEVELOPMENT_BUILD_LABEL`, `DEVELOPMENT_BUILD_DETAIL`) and `main.rs` logs the detail constant, so the log and Shift+S say the same thing. The chip is a Warning like `⚠ DECODER STUB`: `!` acknowledges it and it never changes the TX verdict. It ranks after every other warning and sticky alert, so its 59-column label never pushes one that needs action off an 80-column strip.
- `pancetta-core::version_string()` stays unchanged because `pancetta-core` is published (I24). `--plain` gets no notice; the log file carries the line. `[profile.dev.package.pancetta-ft8]` keeps the decoder's debug assertions and overflow checks in development builds; dropping them is the trade-off filed as PAN-648.
- The runbook installs the station with `cargo install --path pancetta --locked`, so a rebuild never replaces the binary a running station uses, and the systemd unit's `%h/.cargo/bin/pancetta` is already right. The release workflow greps `info` for `Build profile: release`.

## Development decoder profile (PAN-648, 2026-12-31)

- The owner approved release-speed decoding for development builds on 2026-12-30. `[profile.dev.package.pancetta-ft8]` sets `opt-level = 3`, `debug-assertions = false`, and `overflow-checks = false`. `[profile.test.package.pancetta-ft8]` restores both checks to `true`; every other crate retains them in development builds.
- `pancetta-ft8/build.rs` emits `PROFILE` as `PANCETTA_FT8_BUILD_PROFILE`. `build_profile_checks_tests` makes a `debug_assert!` fire and a `u8` addition overflow when `PROFILE` is `debug`. Release-family tests skip the probes because `cargo test --release` is a documented workflow. A constant `assert!(cfg!(debug_assertions))` raised a clippy warning. `cargo test --profile dev` fails the guard deliberately.
- Over seven alternating rounds on the 13 fixtures (AMD Ryzen 9 5950X, one worker, unlimited budget), development decode CPU was a median 10,383 ms against 10,282 ms for release. The paired median ratio was 0.994, versus 1.018 with both checks on. Every run delivered the same 73 decodes. PAN-588's 27 % gap had already shrunk on this commit: planning measured 1.8 % on the default corpus. With LDPC early stop disabled, planning saw about 9 % before the change and 6 % after it. The residual cost most likely comes from release code generation settings such as fat LTO and one codegen unit; the owner decision covers the checks.
- Cargo keys artifacts by profile name. `cargo build` and `cargo test` did not share decoder artifacts, so this split adds no rebuild. A development-built `opt_profile` now reports `debug_assertions: false`. `opt_gate.py` remains unchanged because its `run` command builds release collectors.
- The station's development-build warning wording is unchanged; PAN-688 covers it. Raspberry Pi 5 was not measured.

## Merge-group-verified pushes skip the heavy lanes (PAN-367, 2026-11-19)

Every merge through the native merge queue ran CI twice on a byte-identical
tree: the `merge_group` run, then the `push` run GitHub fires 26-29 s later
when the queue fast-forwards `main` to the group head (14 of 14 sampled
commits had both runs on the same SHA). The push run spent ~95 of ~100
runner-minutes on `Workspace Check` + `Workspace Tests` and averaged ~27 min
wall clock; its two observed failures (a flaky workspace test, a rustup
download timeout) were noise on trees the merge group had already passed.

- **Mechanism.** The push run's `changes` job looks up
  `actions/workflows/ci.yml/runs?head_sha=$SHA&event=merge_group&status=success`
  (paginated; `event`/`head_sha`/`conclusion` re-checked in jq — a check-run
  payload carries no `event`, so the ticket's single `commits/$SHA/check-runs`
  call cannot separate the merge-group suite from the push suite), then the
  matched run's jobs (`filter=latest`), and publishes
  `merge_group_verified=true` + `merge_group_run=<id>` only when job
  `Workspace Check` and at least one `Workspace Tests (n/4)` concluded
  `success`. The run-level conclusion alone is not proof: a notes-only merge
  group is green with every Rust lane skipped (PAN-172). A `::notice::` and a
  step-summary line record `already verified in merge group <run_id> (<url>)`;
  a non-skip push writes the reason instead, so every push explains itself.
- **Lane set.** Only `workspace-check` and `workspace-tests` gain the
  `merge_group_verified != 'true'` term (identical strings, as the nextest
  guard requires). The ticket's "FT8 Tests" lane no longer exists (folded into
  `workspace-check` by PAN-321) and `cross-platform-check` never ran on push.
  Clippy, Format, Cargo Deny, Research Check, `research-scan-tests`,
  `changes` and the `ci` aggregator still run on every push.
- **Cache-warm exception.** A push that changes `**/Cargo.toml`,
  `**/Cargo.lock`, `rust-toolchain.toml`, `.cargo/**` or
  `.github/workflows/ci.yml` (paths-filter key `cache_inputs`) still runs both
  lanes. The push run is the only writer of those two rust-cache generations
  (all 17 live caches sit on `refs/heads/main`); skipping unconditionally
  would leave PRs restoring stale generations after every manifest change
  until the weekly schedule. 4 of 14 sampled pushes still run in full. This
  is a deliberate deviation from a literal reading of the ticket's skip
  scenario for those commits; the cost is ~25 min of wall clock on a push that
  changes a manifest, the benefit is no silent PR-build regression for a week.
- **Fail closed.** The lookup step runs only on `push`, has
  `continue-on-error: true`, writes `verified=false` first, never uses
  `set -e`, and every error path (gh failure on either call, unparseable
  response, no matching run) appends its reason to the step summary and exits
  0. The lanes' `!= 'true'` gate treats empty or failed output as "run".
  `changes` stays out of the aggregator's `needs`, so this adds no new way
  for the aggregator to go green without work (the pre-existing fail-open
  when `changes` itself fails is unchanged and remains a separate follow-up).
- **Dispatch/schedule by construction.** The step's `if` is
  `github.event_name == 'push'`; every other event leaves the output empty
  and its lanes' existing terms are untouched, so scheduled and manual runs
  still test everything.
- **Main Alert.** `main-alert.yml` is untouched (a credenza inlined copy;
  change it there first). Its `workflow_run` contract — workflow name `CI`,
  the push trigger, and `effective_success` requiring at least one non-skipped
  job — accepts a verified-skip push run, because the cheap lanes, `changes`,
  `research-scan-tests` and `ci` all still ran; a green skip-push closes an
  open main-red issue exactly like today's notes-only green pushes (replayed
  live against notes-only push run 44190682420 during research, and offline by
  the guard).
- **Measured saving.** ~95 of ~100 runner-minutes and ~25 min wall clock per
  merged PR that skips (10 of the 14 sampled commits).

Offline coverage: `scripts/ci/test-ci-merge-group-verified.sh` (stub-`gh`
cases `verified`, `two-pages`, `notes-only-mg`, `no-run`, `gh-fails`,
`jobs-fails`, `cache-inputs`, plus a Main Alert `effective_success` replay)
and the widened matrix in `scripts/ci/test-ci-merge-group-scope.sh`. Live
runner behaviour is post-merge observation: the first push after a
non-manifest PR merge should show both heavy lanes skipped with the summary
line present, and the first push after this change's own merge runs in full
(it changes `.github/workflows/ci.yml`, a cache-key input — the exception
exercising itself).

## No config discovery in the working directory (PAN-360, 2026-11-22)

1. The current directory is no longer a config search location. It was
   the first row of the default search, so the same user and `HOME` got a
   different station depending on where the shell was. A stray
   `pancetta.toml` in a shared directory could also leak fields that
   survive a later file under the merge rules (`SkipNone` fields such as
   `station.operator_name` and `rig.data_mode`, `Extend` maps such as
   `network.custom_services`) past a good `~/.pancetta` file (review
   L2-32).
2. The other five rows, the file-name order, the merge rules and
   `--config` are unchanged. `--config ./pancetta.toml` still reads a
   file in the working directory, resolved against it.
3. No hint is printed for a `pancetta.toml` in the working directory that
   is now ignored. A hint would stat the directory the change says must
   not matter. When the cwd file was the only config, the station falls
   back to `N0CALL`, which refuses to transmit. When another file remains,
   settings the cwd file layered on top of it stop applying without a
   message, so the CHANGELOG and `docs/UPGRADING.md` tell operators to run
   `config --validate`, which lists every file read, and to copy the keys
   they still need into the file that remains.
4. The built-in defaults source always loads the embedded defaults. It
   carried the relative path `defaults.toml`, so a file of that name in
   the working directory replaced the defaults without appearing in the
   `config --validate` report. A caller that adds a `defaults` source with
   an absolute path still has that file read, and it is listed like any
   other config file.

## Off chrono: jiff and `UtcTimestamp` (PAN-441, 2026-11-22)

RUSTSEC-2026-0543 marks every chrono release unmaintained, and `deny.toml`
carried a temporary ignore for it (PAN-430/PAN-431). The workspace now uses
`jiff` 0.2 (`default-features = false`, `std` + `serde`; no time-zone
database, every use is UTC), sqlx's unused `chrono` feature is off, chrono is
gone from `Cargo.lock`, the ignore is deleted, and
`scripts/ci/test-dependency-policy.py` forbids chrono for every target.

**jiff, not `time`.** jiff's MSRV (1.70) sits below `pancetta-core`'s
registry MSRV of 1.88, where `time` 0.3.55 needs exactly 1.88; jiff's
`strptime` accepts the ADIF date and time shapes chrono accepted, where
`time` rejected four; and its RFC 3339 reader is about as lenient as chrono's.

**One instant type.** `pancetta_core::time::UtcTimestamp` wraps
`jiff::Timestamp` and replaces `DateTime<Utc>` everywhere. Its serde and
`Debug` forms write `YYYY-MM-DDTHH:MM:SS[.frac]Z`, `to_rfc3339()` writes
`+00:00`, and `Display` writes `YYYY-MM-DD HH:MM:SS[.frac] UTC`, exactly as
chrono did. The fraction is omitted when zero and otherwise printed with 3, 6
or 9 digits (jiff's own writer trims trailing zeros, so `.500` would become
`.5`). Keeping the digit groups keeps SQLite's text `ORDER BY created_at`
and the `check_duplicate` text comparison in time order, and keeps stored
JSON, ADIF `APP_PANCETTA_CONTEST_CONTEXT` values and the qso.db checksums byte
for byte. Parsing trims leading whitespace and truncates fractions past nine
digits, so every string chrono read still reads, except text with
whitespace inside the date, time or offset (`2026 -11-04T14:30:00Z`), which
chrono skipped and jiff rejects. A wrapper, rather than a
`#[serde(with = ...)]` annotation per field, covers the 84 serialized fields
(tuple fields included) by construction. `pancetta/tests/utc_timestamp_invariant.rs`
fails on any raw `jiff::Timestamp` outside `pancetta-core/src/time.rs`, its
tests and `pancetta/src/build_identity.rs` (the build script cannot depend on
`pancetta-core`). The fixtures in `pancetta-qso/tests/fixtures/pan441/` were
written by the chrono build and still round-trip byte for byte.

**Durations and civil types.** Durations use `jiff::SignedDuration` directly;
no serialized type holds one, so only log text changes (`TimeDelta { secs:
180, nanos: 0 }` becomes `3m`). `SignedDurationExt` gives the `i64`
millisecond, microsecond and nanosecond readings and `to_std` the chrono
code used. `UtcTimestamp`'s calendar accessors return chrono's widths (`u32`,
`i32`), because jiff's `i8` fields overflow in arithmetic such as `hour * 60`.
`NaiveDate`/`NaiveTime`/`NaiveDateTime` became `jiff::civil::{Date, Time,
DateTime}`.

**Two narrowed edges, malformed data only.** jiff cannot hold a leap second,
so ADIF `TIME_ON 235960` or a stored `...:60Z` now reads as `:59`
(`adif_leap_second_reads_as_59`); chrono's `Utc::now()` never produced one.
jiff's range ends near year 9999, so ADIF `QSO_DATE 99991231` now fails with
`AdifError::InvalidDateTime` (`adif_year_9999_is_rejected`) where chrono
accepted it. `UtcTimestamp::strftime` writes a year below 0 with the sign
inside the four-character `%Y` width (`-027`, where chrono wrote `-0027`);
only malformed data carries such a year, and
`documented_narrowings_from_chrono_hold` pins both narrowings.

## SQLite 3.54 through sqlx 0.9 (PAN-394, 2026-11-24)

RUSTSEC-2026-0459 covers SQLite below 3.54.0, which can return leftover
process memory when it opens a database next to a crafted `-wal` file. The
owner accepted the risk on PAN-390 while no sqlx release accepted a patched
`libsqlite3-sys`. `sqlx-sqlite` 0.9.1 accepts `libsqlite3-sys >=0.30.1,
<0.41.0`, so the workspace now uses sqlx 0.9.1 with `libsqlite3-sys` 0.40.0,
which bundles SQLite 3.54.1, and the `deny.toml` ignore is deleted.
`qso_index_runs_on_sqlite_patched_for_rustsec_2026_0459` asks the open pool
for `sqlite_version()` and fails below 3.54.0.

**`sqlite-bundled` plus `sqlite-unlock-notify`, not `sqlite`.** In sqlx 0.9
the `sqlite` feature is `sqlite-bundled` plus extension loading, deserialize
and unlock-notify. sqlx-sqlite 0.8.6 always built SQLite with unlock-notify
and always compiled the other two: it had no `load-extension` or
`deserialize` feature, so `SqliteConnectOptions::extension` and
`SqliteConnection::serialize`/`deserialize` were in every build. sqlx 0.9
puts them behind those features. Both `pancetta-qso` and the `pancetta`
dev-dependency request `sqlite-bundled` and `sqlite-unlock-notify`, which
gives the same `libsqlite3-sys` feature set as 0.8.6: `bundled`,
`bundled_bindings`, `cc`, `pkg-config`, `unlock_notify` and `vcpkg`. The
three sqlx-sqlite APIs above are no longer built, and nothing in the
workspace calls them. The bundled SQLite library is still compiled with
`SQLITE_ENABLE_LOAD_EXTENSION=1`, so only sqlx's Rust wrappers change.
Unlock-notify matters for a `:memory:` index (`--replay`, `new_in_memory`),
which sqlx opens with a shared cache: without it a pooled reader fails with
"database table is locked" while another connection holds an uncommitted
write, instead of waiting for the commit.
`in_memory_index_reader_waits_for_a_shared_cache_writer` covers that wait.
The file-backed `qso.db` uses no shared cache.

**Two `cargo update` steps.** `cargo update -p sqlx` leaves
`libsqlite3-sys` at 0.30.1, because sqlx-sqlite 0.9.1 still accepts it.
`cargo update -p libsqlite3-sys` then moves it to 0.40.0. A lockfile
regenerated after a merge conflict needs both commands.

**No direct `libsqlite3-sys` floor.** Cargo Deny, with an empty `ignore`
list, fails any lock below 0.39, and the version test fails at runtime below
SQLite 3.54.0. A direct dependency that no source file names would also trip
`cargo machete`.

**`AssertSqlSafe`.** sqlx 0.9 refuses a dynamic SQL string unless it is
wrapped in `sqlx::AssertSqlSafe`. `async_database.rs` has four: the
`search_qsos` and `search_qsos_records` builders, whose values are all bound with `?` and whose only
interpolation is the clamped `u32` `LIMIT`; `VACUUM INTO`, whose target has
no bind form and is escaped by `escape_sqlite_string_literal`; and the
confirmed-count query, which formats the constant `CONFIRMED_QSO_SQL`. Any
new dynamic SQL needs the same wrapper and a comment saying why it is safe.

## Registry MSRV check (PAN-468, 2026-11-24)

`pancetta-core` and `pancetta-ft8` declare `rust-version = "1.88"` (PAN-384). The
`#![deny(clippy::incompatible_msrv)]` in each `lib.rs` catches std APIs newer than 1.88 in
the crates' own source, but not a newer language feature or any dependency. The
`workspace-check` job now installs 1.88.0 next to the pinned 1.98.0 and runs
`cargo +1.88.0 check --locked -p pancetta-core -p pancetta-ft8` for the default,
`--all-features` and `--no-default-features` builds; `scripts/ci/test-ci-msrv.sh` ties that
version to both manifests.

- **A step, not a job.** A new aggregator job breaks `test-ci-cargo-coverage.sh` and
  `test-ci-merge-group-verified.sh`, and one outside the aggregator is advisory only. The step
  inherits the checkout, system headers and `code` path gate, as the PAN-384 dry-run does.
- **Plain cargo, not `cargo hack`.** No new pinned tool, and cargo already names the
  dependency: a 2026-11-24 probe that patched in a copy of `hound 3.5.1` declaring
  `rust-version = "1.89"` printed `hound@3.5.1 requires rustc 1.89`. The real `hound` declares
  none and passes. `cargo tree -i <dep>` shows who pulled a failing dependency in.
- **`--locked`, and `CARGO_TARGET_DIR` under `runner.temp`.** A stale lockfile fails instead of
  re-resolving, and the 1.88 artifacts stay out of the rust-cache; the check takes about 30 s.
- **No fresh-resolve lane.** CI proves the committed `Cargo.lock`. A lane that re-resolved
  would fail unrelated PRs whenever an upstream release raised its MSRV.

## PAN-410: remove unused serialized settings

The consumer guard has no waivers. It parses source and discards only
`#[cfg(test)]` items, keeping production code later in a file. Station-called
config methods count, except defaulting, merging and validation plumbing. The
lexical floor still accepts name collisions and literals. The local-only research
crate is outside the runtime corpus.

The 194 unused settings were removed, including four name collisions in the old
waiver list. Old files load with one sorted warning listing removed paths, with
tables bracketed. PAN-303 removed-section warnings remain separate. PAN-524
tracks the stricter identifier-only guard and other collisions. Optional values
absent from generated defaults and user-defined map entries remain outside
enumeration.

## PAN-524: identifier-only consumer guard and 24 more removals

The consumer guard now counts a schema leaf as read only when it appears as a
Rust identifier in runtime code. Words in string literals and doc comments no
longer count. Files reached only through an out-of-line `#[cfg(test)] mod x;`
declaration are excluded. The guard resolves those files from the
declarations themselves, including `#[path = "..."]`, not from file names.
`fmt` joins `default`, `merge_with`, `validate_section` and `validate` as
plumbing, so a hand-written `Debug` impl that names every field is not a read.

`network.remote_gateway.allow_network_exposure` now has a real station read.
`RemoteGatewayConfig::check_bind_exposure(addr)` holds the loopback-or-opt-in
rule. `validate_section` and the coordinator's gateway start both call it, the
second just before `TcpListener::bind`. The guard reaches the setting through
that station call, and the bind site enforces the policy itself instead of
trusting that validation ran.

The 24 removed settings reuse the PAN-410 removed-settings warning.
`REMOVED_SETTINGS` grows from 128 to 152 entries, and an old file still loads
and validates with one warning listing them. Four of them,
`audio.noise_reduction.strength`, `rig.power_control.protection.max_power_watts`,
`audio.recording.format` and `audio.recording.sample_rate`, share their leaf
name with a real identifier elsewhere in runtime code. No lexical rule can
catch that kind of collision.

Follow-up finding: a typed probe marked every schema field `#[deprecated]` and
read the compiler warnings. It found 104 more settings that runtime code never
reads, beyond these 24: audio 23, network 5, rig 20, station 4, ui 52. One is
`rig.ptt.timeout_seconds`. It looks like a PTT safety setting, but nothing
reads it; the Hamlib watchdog uses the constant `PTT_SAFETY_TIMEOUT_SECS`.
These need a separate typed audit, not another lexical guard rule.

## RUSTSEC-2026-0620 accepted for snow's curve25519-dalek only (PAN-523, 2026-12-01)

RUSTSEC-2026-0620 (issued 2026-11-29) covers curve25519-dalek's AVX-512
(IFMA) backend below 5.1.0. PR #800 (PAN-451) moved the ed25519-dalek and
x25519-dalek copy to 5.1.0 and added a `deny.toml` ignore for the 4.1.3 copy
snow 0.10.0 pins. The owner accepted that copy on PAN-525 (option A). In 4.1.3
the IFMA backend compiles only under `cfg(nightly)`, which its build script
sets only for a nightly rustc, and `rust-toolchain.toml` pins stable 1.98.0.

A bare advisory ignore would also let an affected copy through another parent
pass. The `allow = ["snow@0.10.0"]` on this advisory ignore requires every direct
dependent of each affected copy to be snow 0.10.0. Cargo Deny uses the advisory
itself to identify affected versions, including prereleases such as 5.0.0-rc.1.

snow 0.10.1 (2026-11-30) and later require curve25519-dalek `^5.1`. The 4-day
release cooldown in `.github/dependabot.yml` holds them until 2026-12-04. When
the lockfile moves to one, delete the ignore. Cargo Deny then reports
`advisory-not-detected` if the ignore is still present.

## A new advisory blocks the pull request that brings it in, not every pull request (PAN-639, 2026-12-30)

Three RustSec advisories in two months (RUSTSEC-2026-0459, PAN-390;
RUSTSEC-2026-0543, PAN-430; RUSTSEC-2026-0620, PAN-526) each turned every open
code pull request red until main changed, and seven of the eleven tickets they
raised were duplicates filed by blocked work. The Cargo Deny job now splits:

- **`bans licenses sources` stay absolute on every event.** The pinned
  `EmbarkStudios/cargo-deny-action` runs `check bans licenses sources`.
- **Pull requests and merge groups fail only on a new advisory finding.**
  `scripts/ci/deny-advisories.sh --base <sha>` scans the checked-out event head
  and the event's own base commit (`pull_request.base.sha` or
  `merge_group.base_sha`, never a moving branch ref) in a temporary worktree,
  each with its own `Cargo.toml`, `Cargo.lock` and `deny.toml`, against one
  RustSec database fetched once. A finding is keyed by advisory id (one id
  covering several crate versions is one finding) or by
  `yanked:<crate>@<version>`. A key both trees report is logged
  `<key> already on main (<packages>)` and does not block; a key only head
  reports fails as `New advisory finding <key> (<packages>)`. Removing an
  owner-approved ignore makes its id new, because the base scan read the base
  `deny.toml`.
- **Main stays absolute.** Push, schedule and manual runs call
  `--absolute` and fail on every finding. Cargo Deny now runs on every push to
  main even when the change filter is false, so an unrelated push cannot close
  the main-red issue while an advisory persists. `deny.toml` and the gate
  script joined the `code` filter so a policy-only pull request runs it.
- **One main-red issue names the id.** A failed absolute scan on a push or
  schedule publishes its sorted RustSec ids as the `deny` job output
  `advisory_ids`. The `deny-advisory-report` job (no checkout, `permissions: {}`)
  then fails under the name `Cargo Deny advisories (<ids>)`, and the existing
  Main Alert copies failed job names into the `main is red: CI` issue: the first
  red run opens it, later red runs comment on it, a replayed attempt adds
  nothing, and the next green run closes it. Main Alert itself (a credenza copy)
  is unchanged. A yank alone, a licence failure or a tool failure publishes no
  id; `deny` still fails and the issue still opens with the `Cargo Deny` job.
- **Fail closed.** A missing base commit, a failed database or index fetch, an
  ERROR log line, a malformed JSON line, an unexpected error diagnostic code, a
  missing summary, a summary count that disagrees with the diagnostics, or an
  unexpected exit code fails the gate with a diagnostic. The advisory step runs
  after a successful checkout even when the policy step failed, so a licence
  failure cannot hide a main advisory; both fail the job, and `CI` reads `deny`.
- **The parser is tied to cargo-deny 0.22.2.** CI installs that release from its
  checksum-verified tarball for the comparison, because the Docker action cannot
  hand its JSON stream to a later step. A version bump means re-reading the JSON
  stream and refreshing the fixtures in `scripts/ci/test-ci-deny-advisories.sh`.
- **Local pre-push mirrors it.** `scripts/check.sh` runs the absolute
  `cargo deny check bans licenses sources`, then compares advisories with the
  locally fetched `refs/remotes/origin/main`. It never contacts the remote; with
  no local `origin/main` it stops and asks for `git fetch origin main`.

This changes when an advisory blocks, not who may accept one: an advisory
ignore in `deny.toml` still needs the owner's sign-off (PAN-390, PAN-430,
PAN-526). Owner decision relayed 2026-12-30. The OSV scan in
`supply-chain.yml` already blocked only on advisories new in a pull request;
moving off chrono or snow, per-platform policy (PAN-616) and a fleet-wide
weekly scan (HAG-151) are separate work.

## The standalone FT8 lane runs through nextest's ci profile (PAN-513, 2026-12-04)

Workspace Check ran the default-feature pancetta-ft8 tests with plain `cargo test`, so
libtest ran `pan318_overlap_tests` beside the other tests in its binary, outside the
`threads-required = "num-cpus"`, `retries = 1` override `.config/nextest.toml` gives it in
Workspace Tests. `standard_overlap_matches_sequential_fixtures` compares two decodes under
the 250 ms Standard budget. That budget already runs out on three of its five fixtures with
no load, so the equality holds only while both drivers cut at equivalent points. PR #793
changed only `pancetta-tui` and failed it on `websdr_test7.wav`, 18 against 19 decodes, the
swing decode being `OE3UKW R7IW LN35`.

- **The step runs `cargo nextest run --profile ci -p pancetta-ft8 --no-fail-fast`** after the
  same pinned 0.9.151 install as Workspace Tests, so every ci-profile override applies in both
  lanes. `cargo test -p pancetta-ft8 --doc` keeps the default-feature doctests, which nextest
  does not run. `scripts/ci/test-ci-nextest.sh` rejects a return to plain
  `cargo test -p pancetta-ft8`. Both runners selected the same 803 tests.
- **Evidence (2-CPU container, 2026-12-04).** Pinned to two cores with a busy loop on one, the
  plain test binary failed 4 of 15 runs at the parity assertion, with the same swing decode.
  Without the busy loop it failed 4 of 30, at the entry-timing check. The nextest command
  failed 0 of 15 and 0 of 30 and never retried. The parity test run alone passed 20 of 20
  under the busy loop, so the trigger is the binary's own concurrent tests, not uniform host
  load.
- **Not chosen.** `--test-threads=1` serializes the whole crate, including the 23
  `wav_decode_tests`. A test-local lock fixes one binary and repeats the isolation policy. A
  comparison independent of where the budget runs out needs a deterministic decode clock in
  the publishable crate.
- **Limits.** Isolation and one retry do not shield a test from other processes on the host.
  Local `cargo test -p pancetta-ft8` still runs the overlap tests in parallel; run
  `cargo nextest run --profile ci -p pancetta-ft8` to match CI.

## macOS compiles every test target on every code PR (PAN-516, 2026-12-04)

The macOS leg of `cross-platform-check` ran `cargo check` on the default
members and the PAN-264 microphone step, `cargo test -p pancetta --bin
pancetta -- responsibility:: mic_access::`. That step builds the `pancetta`
binary's whole unit-test target, and the arguments after `--` choose which of
its tests run rather than which code compiles, so the binary's `cfg(test)`
code was type-checked all along. What the leg never type-checked was every
other test, example and bench target, including the `pancetta_lib` library's
unit tests and the integration tests under `pancetta/tests/`. The
`libc::openpty(..., &size)` call PAN-301 added to `pancetta/tests/config_cli.rs`
landed through that gap, and PAN-501 fixed it: Linux CI stayed green while
every Mac stopped building `cargo test --workspace --features transmit`.
macOS's `openpty` takes `*mut winsize` where glibc's takes `*const winsize`,
and only a check of that integration-test target sees the mismatch.

- **Two compile-only steps in the existing macOS leg.**
  `cargo check --workspace --exclude pancetta-research --all-targets --features transmit`
  is the Windows command from PAN-286 for the host target; it compiles
  `cfg(test)`, `tests/`, examples and benches. `cargo check -p pancetta
  --features test-harness --test coord_sim --test tx_ptt_integration` adds the
  two TX-worker tests that `--all-targets` skips because their required feature
  is off; Linux compiles them in `workspace-check`. Each step carries
  `if: runner.os == 'macOS'`.
- **Compile-only.** Check mode type-checks every target, which catches a libc
  signature mismatch. Crate code gets no codegen, and no test binary links or
  runs. Build scripts and proc macros still compile and run, so a macOS
  C-toolchain break in a build script also fails these steps. Linking and
  running the tests on a real Mac belong to PAN-515.
- **A step, not a job or a lane split.** A new job changes the cache-job set and
  aggregator `needs` that `test-ci-cargo-coverage.sh` pins, joins the lane list
  in `test-ci-merge-group-scope.sh`, and pays another runner start.
- **The default-member `cargo check` stays.** It checks the default-feature
  build; the new step checks `--features transmit`, which turns on
  `pancetta-ft8/transmit`, `cpal`, `serde` and `serialport`. Neither replaces
  the other.
- **No `-D warnings`**, matching the Windows step.
- **Fix, never weaken.** A macOS-only break that these steps expose is fixed in
  the PR that exposes it, as PAN-501 did. The steps are never scoped down or
  made non-blocking to reach green.
- **Cost.** Over 23 successful PR runs before this change the macOS leg took a
  median of 415 s and at most 611 s; the Windows `--all-targets` step took a
  median of 163 s. On a 32-core Linux container the two commands took 3 min
  8 s cold and 36 s right after it; the second re-checks `pancetta-ft8` and
  its dependents without `transmit`, as Linux's own command does. The estimate
  is 2 to 5 minutes more on macOS, unmeasured on a Mac when this was written. The leg finishes well before the Workspace
  Check and Workspace Tests lanes that set the required `CI` check's time, so
  the extra minutes are off the critical path.
- **Cache.** rust-cache saves only on `main`, and the lane does not run on
  `push`. PR runs build the new artifacts cold until the weekly schedule or a
  manual `workflow_dispatch` on `main` writes the `cross-macos-latest` cache.

`scripts/ci/test-ci-windows-lane.sh` and `scripts/ci/test-ci-cargo-coverage.sh`
pin both commands with their macOS-only `if`, so deleting a step, dropping
`--all-targets` or removing the guard fails `research-scan-tests`. The Windows
leg still skips the two `test-harness` tests; that gap is not part of PAN-516.

## Consumer guard exclusions are pinned (PAN-527, 2026-12-04)

- The serialized-key guard (`pancetta-config/tests/serialized_key_consumers.rs`) names its
  exclusions in `EXCLUDED_CRATES` (`pancetta-config`, `pancetta-research`), `EXCLUDED_DIRS`
  (`tests`, `target`, `thoughts`) and `PLUMBING`. Each exclusion can only shrink the corpus,
  so the real-tree test cannot notice one being removed. Fixture tests over a temporary
  workspace fail when any entry is removed, and
  `every_exclusion_names_a_real_crate_or_config_method` fails when an entry names a crate or
  config method that no longer exists.
- `ConfigLoader::apply_environment` joined `PLUMBING` because assigning a field from a
  `PANCETTA_*` variable writes it without consuming it. When measured on 2026-12-04 it
  admitted no key that nothing else reads. All nine names it assigns are runtime
  identifiers elsewhere, and the unreferenced set was the same with and without it under
  both the literal and the identifier-only rule. With those nine names removed from the
  runtime corpus, `station.power_watts`, `audio.sample_rate` and `audio.recording.sample_rate`
  passed only through it.
- `known_top_level_keys` and the `warn_unknown_*` methods name only `default`, `format` and
  `items`, each read elsewhere, so they stay off the list.
- The guard also records trait default method bodies, names the file on a parse failure in
  both walkers, and treats `#[cfg(all(test, ..))]` items as test-only.
  `#[cfg(any(test, feature = ".."))]` stays live.
- Bare-name method keying is unchanged. Calls are untyped in a lexical guard, and the
  name-level plumbing list is the remedy.

## PAN-531: decoder vectors and crate release tags

The FT8 reference is dispensa `contracts/decoder/ftx-cycle.vectors.v1.json` (DSP-10, Q-0092). The repository vendors a reconstructed baseline in `pancetta-ft8/tests/fixtures/dispensa/ftx-cycle.vectors.v1.json`: dispensa was private to this CI token, so the 44 expected values were regenerated on 2026-12-06 from `7f8078b19d759e24f50adb1efd0b3fd75371a39d` with ft8_lib `9fec6ca39886edbf96f4f5e71edc76da5074e871`. The test records provenance and checks the four existing WAV hashes, message multiplicity, frequency, time and SNR. Its integration-test target runs in the required standalone and transmit CI lanes. Re-import against upstream bytes remains a future provenance check.

The reference environment for CI and historical replay is a native x86-64 host with AVX and FMA, so rustfft selects its AVX planner (PAN-543), running glibc 2.39 (Ubuntu 24.04), whose libm produced the listed values (added by PAN-531 after PR #825's CI failure). Both required CI lanes set `PANCETTA_REQUIRE_DISPENSA_AVX=1`. With that variable, the test fails unless rustfft can create that planner and `gnu_get_libc_version()` reports exactly 2.39. Without it, any other host checks the JSON and the WAV hashes and skips the decode comparison. It passes and names the skip on stderr, which a passing test shows only under `--nocapture`. The comparison keeps the 1 dB SNR tolerance. Two replays outside that environment moved `CQ RT4S LO36` in `jtdx/190227_155815.wav` by 2.4 dB: rustfft limited to SSE on the same host, and the unchanged test binary run against Ubuntu 26.04's glibc 2.43. The second is what failed PR #825's CI once `ubuntu-latest` became 26.04, so `workspace-check` and `workspace-tests` run on `ubuntu-24.04` with their own rust-cache keys, and `scripts/ci/test-ci-nextest.sh` asserts both. Moving those lanes to another image changes the reference environment and needs its own decision first.

The crate is 0.9.8 on this branch. After merge and green required CI, replay the merged test and JSON at each historical target with that target's own manifest, lockfile, WAVs and ft8_lib submodule:

```sh
# On a reference-environment host (x86-64 with AVX and FMA, glibc 2.39), in separate
# disposable checkouts of each revision:
git submodule update --init -- pancetta-ft8/vendor/ft8_lib
# Copy the merged dispensa_vectors_test.rs and ftx-cycle.vectors.v1.json into each checkout.
PANCETTA_REQUIRE_DISPENSA_AVX=1 cargo test --locked -p pancetta-ft8 --test dispensa_vectors_test -- --nocapture
```

Require 44 decodes across four fixtures at both `7f8078b19d759e24f50adb1efd0b3fd75371a39d` and `d0c2ff4714cf4a4a45e1818e1b820b6dc2c0febf`. Check existing remote refs before tag creation. A matching tag is reused; a conflicting tag blocks release. The tags are immutable.

```sh
git ls-remote --tags origin 'pancetta-ft8-v0.9.6*' 'pancetta-ft8-v0.9.7*' 'pancetta-ft8-v0.9.8*'
git tag -a pancetta-ft8-v0.9.6 7f8078b19d759e24f50adb1efd0b3fd75371a39d -m "pancetta-ft8 0.9.6"
git tag -a pancetta-ft8-v0.9.7 d0c2ff4714cf4a4a45e1818e1b820b6dc2c0febf -m "pancetta-ft8 0.9.7"
git push --atomic origin refs/tags/pancetta-ft8-v0.9.6 refs/tags/pancetta-ft8-v0.9.7
git ls-remote --tags origin 'pancetta-ft8-v0.9.6*' 'pancetta-ft8-v0.9.7*'
```

The two peeled `^{}` refs must equal the two full revisions above. Publish `pancetta-ft8-v0.9.8` from the CI-verified merge commit and check its peeled ref against that commit. The crate tags use `pancetta-ft8-v*`; the workspace release workflow only listens to `v*`.

## CodeQL advanced setup (PAN-556, 2026-12-12)

`.github/workflows/codeql.yml` analyses `rust` and `actions` on every PR and push to `main`, weekly (Wednesday 05:37 UTC) and on dispatch.

- **Default setup stays off.** #162 added a CodeQL workflow on 2026-07-18, and #174 removed it the next day because GitHub rejects advanced-config uploads while default setup is on. Turning default setup back on breaks this workflow the same way.
- **Category `/language:<lang>`.** It matches default setup's category, so the alerts default setup raised close when this analysis stops reporting them. Without it, results are keyed on the workflow path and job, and those alerts never close.
- **`build-mode: none`, no submodules, no apt packages.** Rust supports only `none`. Extraction succeeds without `ft8_lib` and without ALSA headers.
- **Not a required check.** A Rust analysis takes about 30 minutes. The required checks stay CI, Supply Chain and Codex review.
- **No merge-queue run (PAN-641, 2026-12-27).** The queue squashes and lands the commit it tested, so the push run analyses that same commit minutes later and uploads it for `main`. A `merge_group` run uploaded for the temporary `gh-readonly-queue/...` ref, and no branch rule reads code-scanning results, so the queue run had no consumer. Push runs share one concurrency group, so when a third merge lands while an analysis is still running, GitHub replaces the pending push run and the middle commit gets no analysis of its own; the alert list for `main` still ends on the newest commit. Section 4 of `scripts/ci/test-ci-action-pins.sh` fails if `merge_group` returns.
- **Permissions.** The top level is `contents: read`, and only `analyze` holds `security-events: write`. Section 4 of `scripts/ci/test-ci-action-pins.sh` asserts the triggers, the languages and this split.
- **Rust results are in test code.** A local CodeQL 2.27.6 run on 2026-12-12 found 41 `rust/hard-coded-cryptographic-value` and 8 `rust/cleartext-logging` results, none outside tests. They are dismissed as "used in tests" and are not filtered: 13 sit in inline `#[cfg(test)]` modules that no path filter reaches, and dropping the rule would also hide production code.

## Fallback sweep computes only the tones it reads (PAN-584, 2026-12-24)

When a sync candidate fails its coarse decode, the native decoder sweeps up to 21 time/frequency trials (7 eighth-symbol offsets × 3 frequencies). Each trial used to mix the audio to baseband, window it and run a 1920-point complex f64 FFT per symbol (79 symbols), then read 8 bins. The sweep's default trials now read `pancetta-ft8/src/decoder/sweep_tones.rs`'s `SweepToneBank`, one per rayon worker inside `SweepScratch`.

- **Identity.** For a symbol starting at sample `s`, `FFT(b)[k] = exp(-j2π f s/fs) · Σ_m x[s+m]·K_k[m]` with `K_k[m] = w[m]·exp(-j2π(f + k·fs/sps)·m/fs)`. The leading factor has modulus 1, so one real-input table per trial frequency gives every symbol's and every time offset's tone magnitudes. The table is built at most once per trial frequency per sweep, which shares the mixing across the 7 offsets.
- **Kernel.** f64 dot products, two symbols per pass over the table, plain multiply and add (no `mul_add`, so no FMA contraction). An AVX2 build of the same body is picked at run time on x86_64 (`is_x86_feature_detected!`), and a test proves it bit-identical to the baseline build. aarch64 uses the baseline (NEON) build. Nothing is allocated per symbol or per trial; tables are overwritten in place.
- **±0.5 sharing.** The +0.5 trial at a time offset reuses the -0.5 trial's bins 1..=8 when the tone spacing equals the FFT bin `SAMPLE_RATE/sps` (FT8, FT2; never FT4), the offsets match and the frequencies differ by exactly one bin (1e-9 Hz). The -0.5 slot computes the extra bin in a separate 2-wide pass: an 18-wide two-symbol kernel spilled registers and ran 5-7x slower than the 16-wide one in a microbenchmark (1.24 ms against 0.17-0.22 ms per 80-symbol pass), which made the first build of this change reach only +24 % trials at 1000 ms. FT8 therefore builds 2 tables per sweep, not 3.
- **Tracker path.** With `per_candidate_freq_tracker_enabled` (default off), the tracker rotates by absolute sample phase and running state, so that path keeps `par_extract_symbols_complex`, now through `process_with_scratch` with the worker's scratch (bit-identical to the allocating `process`).
- **Unchanged.** The grid and its order, the skips, PAN-313's admission estimates (20 ms sweep, 2 ms trial) and trial counting. A +0.5 trial served from shared bins still counts as an attempt because it still runs its own LLRs and BP.
- **Rejected.** A shared mixed-signal buffer (1.5-1.7x, 7.4 MB per worker) and a complex-window table feeding an FFT with scratch (1.55-1.75x), both measured while planning. Single precision was also left out: the f64 design clears the bar, and f32 moved BP convergence in research's spike.

Gate evidence, `python3 scripts/opt_gate.py run --base origin/main --budgets unlimited,1000,250 --repeat 3 --counters`, base `ba8e006`, 13 fixture recordings, host `x86_64 linux, AMD Ryzen 9 5950X 16-Core Processor, 1 rayon worker, 3 runs per side (alternating)`, shared with other jobs. Both runs print `RESULT: PASS`, with 0 lost and 0 gained at the unlimited budget, 0.00 dB and 0.00 Hz on shared decodes, and identical BP iteration histograms and sweep success grids.

| `--window` | Unlimited CPU per window | Trials done at 1000 ms | Delivered at 1000 ms | Trials done at 250 ms | Delivered at 250 ms |
|---|---|---|---|---|---|
| production (162,000) | 1951 → 1029 ms (−47.2 %) | 19,002 → 30,961 (+63 %) | 72 → 74 | 6,917 → 11,248 (+63 %) | 69 → 70 |
| recorded (180,000) | 3274 → 1533 ms (−53.2 %) | 12,107 → 24,691 (+104 %) | 69 → 72 | 2,687 → 5,765 (+115 %) | 68 → 68 |

Delivered counts are medians over the three runs. No budgeted run lost a decode. Both runs were measured before the branch merged PAN-591 (#881), which changes FT4 budgeting only. Not measured here: the maintainer's 40-window off-air corpus, the FT4 corpus, the hard-200 scorecard, and a Raspberry Pi 5 or Apple Silicon host; those are the pre-merge checks in the PAN-584 plan.

## The layered BP sweep inlines its atanh step (PAN-586, 2026-12-26)

`LdpcDecoder::layered_bp_sweep` now selects the atanh variant in a wrapper and calls a const-generic sweep body. The choice happens once per sweep, outside its check and edge loops. The body calls the same atanh helper as before and keeps the floating-point operation order. It leaves the quadratic check-node product recompute in place. No `mul_add` was introduced. The exact branch's `logf` call remains. The bit-identity test compares the `total` and `c2v` bit patterns after every one of 100 sweeps for both atanh variants and MinSum. The x86-64 gate below checks delivered decodes too. A Raspberry Pi 5 and Apple Silicon still need the same check, since their default target may handle floating-point operations differently.

A non-stripped release disassembly showed a 4,495-byte sweep with 7 indirect atanh calls before the change. After the change it showed a 10,003-byte sweep, 0 calls naming `fast_atanh` and 0 non-`logf` indirect calls. The flooding paths still use function pointers and keep the atanh symbols in the binary; the check inspects calls from the layered sweep.

The in-container gate used the 13 repository fixture recordings, one rayon worker, production windows and five alternating runs per side. The unlimited-budget reference, native and delivered sets matched: 0 lost, 0 gained, and 0.00 dB SNR and 0.00 Hz frequency difference across 214 shared decodes. The gate reported `RESULT: PASS`. A same-build three-run control moved from 1069 to 1054 ms (−1.4 %), below the measured win.

| Budget | CPU per window, base → head | Sweep trials done, base → head | Delivered, base → head |
|---|---:|---:|---:|
| Unlimited | 1284 → 1138 ms (−11.3 %) | 37,343 → 37,343 | 75 → 75 |
| 1000 ms | 836 → 808 ms (−3.3 %) | 25,558 → 28,145 | 73 → 73 median |
| 250 ms | 280 → 271 ms (−3.3 %) | 8,508 → 9,244 | 70 → 70 median |

The product rewrite was measured and rejected. Prefix-continue preserved bits but cost 5-10 % more sweep time with runtime degree. With compile-time degree it saved 9.7 % whole-window CPU against the baseline, while the inlined recompute saved 18.5 % in that comparison. Prefix-times-suffix reassociated multiplication: every sweep differed and the gate failed when `CQ RT4S LO36` in `jtdx/190227_155815.wav` moved by -0.72 dB. Compile-time degree specialization preserved bits but its extra 1-3 percentage points on x86 were inside measurement noise. The ticket's fallback clause keeps the original recompute.

The maintainer's 40-window off-air corpus, Raspberry Pi 5, FT4 corpus and Apple Silicon were unavailable here. On the Pi 5, run `python3 scripts/opt_gate.py run --base origin/main --budgets unlimited --window recorded --repeat 5 --corpus /Volumes/data/pancetta-corpus`. On Apple Silicon, run the same FT8 command. For FT4, add `--protocol ft4 --corpus /Volumes/data/pancetta-corpus/ft4`. Each run must show 0 lost decodes, 0.00 dB and 0.00 Hz on shared decodes, and at least 5 % less CPU per window. The atanh choice stays at the sweep wrapper rather than moving above the full BP iteration loop: the one predictable branch per sweep avoids duplicating the continuation, syndrome and trajectory logic.

## The full test suite runs on a Mac on demand (PAN-515, 2026-12-25)

PAN-501 fixed the macOS build break and two macOS-only test failure classes,
and proved them on Linux. PAN-516 made the macOS leg of `cross-platform-check`
type-check every test target, so the ticket's note that the lane compiles only
default members was stale by the time PAN-515 started. No lane linked or ran
the suite on a Mac. PAN-515 adds `.github/workflows/macos-suite.yml`
(`macOS Full Suite`), which builds and runs
`cargo test --workspace --exclude pancetta-research --features transmit` on
`macos-latest` with `--no-fail-fast`, and publishes the result as public
annotations.

**The run of record.**
<https://github.com/HagaleTechnologies/pancetta/actions/runs/51692504812>
(commit `1bf530e`). The build took 19 minutes. The suite step then hit its
120-minute timeout, so this was not a full run.

- Environment notice: `macOS 26.7.3 (25G342), arm64, Apple M1 (Virtual),
  rustc 1.98.0 (88d9e12ae 2026-08-18)`.
- Totals notice: `28 test runs, 3350 passed, 0 failed, 0 ignored, 0 test
  targets failed`. Linux runs 141 test runs (8438 tests) with the same
  command, so about 113 test binaries did not run on the Mac.
- `0 failed` among the tests that ran.
- One hang: `pancetta/tests/tx_drive_pty.rs::attached_terminal_reaches_the_running_station`,
  the last binary started (`Last test binary started` notice). Class:
  macOS-only. It passes in 0.16 s on Linux, and `.config/nextest.toml`
  neither isolates nor serialises it. Follow-up: PAN-608.
- TLS notices, verbatim:
  - `TLS rejection text (6x)`: `error sending request for url
    (https://127.0.0.1:PORT/); client error (Connect); invalid peer
    certificate: Other(OtherError("“localhost” certificate is not standards
    compliant: -67901"))`
  - `TLS rejection text (1x)`: `ws transport error: connect
    wss://127.0.0.1:PORT/: IO error: invalid peer certificate: UnknownIssuer`
  - `TLS rejection text (1x)`: `External service error: WebSocket connection
    failed: IO error: invalid peer certificate: UnknownIssuer`

**What changed because of it.**

- **The Apple phrase list is what Apple printed.** `APPLE` in
  `test-support/tls.rs` keeps `not standards compliant`, which every HTTPS
  rejection printed, and drops `not trusted`, which came from reading code and
  which the Mac never printed. `tls_security_tests.rs` feeds the observed text
  and asserts that `not trusted` is now refused with `macos = true`. Both
  WebSocket texts carry `UnknownIssuer`, so they need no Apple phrase.
- **The workflow skips the hung test until PAN-608 lands.** The suite step
  passes `-- --skip attached_terminal_reaches_the_running_station`, so the
  remaining binaries run inside the step's timeout, and a `Skipped on macOS`
  notice names the skip and PAN-608 in every run. Only this workflow skips it;
  Linux CI and the developer gate still run it. The push that added the skip
  starts the next run; its result is not recorded here.
- **The result step stays within 10 errors.** The Actions runner keeps only a
  step's first 10 error annotations. Crashed binaries and failed targets are
  printed first, then failed tests, and past 10 the tenth error says how many
  more the job summary lists. `scripts/ci/test-ci-macos-suite.sh` feeds the
  step 12 failures and one crash and checks this.

**Decisions.**

1. **The Mac is GitHub's `macos-latest` runner**, Apple-silicon hardware
   running macOS. It has the same `accept()` flags, libc signatures and
   Security.framework as a desk Mac. It does not cover Intel Macs, other
   macOS versions or a local keychain's trust settings.
2. **A lasting on-demand workflow, not a probe and revert.** It runs only when
   dispatched or when a push edits it.
3. **`push` with a path filter, not `pull_request`.** A push that edits the
   file is the only way to start a run before the pull request exists. main,
   the merge queue and Dependabot never start it. GitHub's path filter compares
   a push with the branch's previous head, so a branch rebased onto or merged
   with a main that changed the file also starts one run.
4. **`--exclude pancetta-research`**, because the PAN-372 guard forbids the
   research crate in CI. Results go out as annotations, because job logs need
   a GitHub login. `rejects_untrusted` prints the rejection text to stderr,
   because libtest hides it in a passing run unless `--nocapture` is given.
5. **Phrase-list rule.** Keep `not standards compliant`, add any other
   non-webpki phrase the Mac prints, and drop `not trusted` unless the Mac
   prints it. It did not.

Not proven by this run: `dispensa_vectors_test` takes its `HashesOnly` path on
macOS, so a pass there checks hashes, not decoder parity. Apple's wording
may come from the 3650-day fixture's lifetime rather than its issuer, so the
macOS HTTPS rejection tests do not prove the issuer check; PAN-609 tracks a
fixture lifetime macOS accepts. The pre-fix
`test_rig_cli` count from PAN-501 (12 reported, 14 emulated) needs the defect
put back on a Mac and is out of scope.

**Re-running.** Actions, `macOS Full Suite`, Run workflow, on any branch. A
run takes about 20 minutes to build and up to 120 minutes to test. Read the
result without a login:
`curl -s https://api.github.com/repos/HagaleTechnologies/pancetta/check-runs/<job_id>/annotations`.

## LDPC attempts stop early when they will not converge (PAN-585, 2026-12-26)

Every layered belief-propagation (BP) attempt could run `LDPC_MAX_ITERATIONS = 100` sweeps. On the 13 fixture recordings 99.9 % of BP iterations went to attempts that never converged (2,698,800 of about 2,701,000, the research phase's count, reproduced by this record's rule-off counters), and three quarters of those were fallback-sweep trials. PAN-585 ends a hopeless attempt early in `belief_propagation_with_features_capturing`'s layered loop (`pancetta-ft8/src/decoder.rs`).

- **The rule.** At iterations 10, 15, 20, 25, 30, 40, 50, 60 and 75 the loop counts unsatisfied checks (`count_parity_errors`), keeps the fewest counted at any checkpoint so far, and stops the attempt when that best-so-far count exceeds the checkpoint's threshold. Counting happens only at checkpoints: counting every iteration cost +8.4 % of window CPU in research, a third of the prize. The early exit takes the exhausted-attempt path at the iteration it stopped: trajectory rows from that iteration on hold the final LLRs and the OSD fallback runs as before. The confidence features still report the full cap (100) as `bp_iterations_used` for every failed attempt, as before PAN-585, so a score that penalises BP iterations sees no change; only the raw exit count and the `bp_failed_iterations` counter see the stop iteration.
- **No sweep ceiling.** The plan shipped a 50-iteration ceiling on FT8 fallback-sweep trials (research: PASS on the fixtures and synthetic set A). On synthetic set B it failed the gate: `SHIFT  native  slot_036.wav::CQ N9JEA LP77  SNR +1.25 dB`, no decode lost. Decoding slot 36 alone: rule off -11.53 dB at dt 0.42 s, ladder plus ceiling -10.29 dB at 0.46 s (a sweep trial that converged after iteration 50 was cut and another grid position won), ladder alone -11.53 dB at 0.42 s. Raising the thresholds (the plan's first fallback) cannot fix a ceiling-caused shift, so the plan's second fallback applies: the rule ships ladder-only. `decode_soft_sweep` and `BpEarlyStopRule::sweep_iteration_ceiling` remain as the seam for a ceiling a future measurement justifies. FT4 never had one: every FT4 ceiling of 50 or less lost or moved a decode in research.
- **Scope.** Only FT8 has a rule (`BP_EARLY_STOP_LADDER_FT8`). FT4 returns none because its table lost a decode off air (see the replay below), and FT2 returns none because it has no measurement. The flooding schedule, `belief_propagation_continue` and any continuation-capturing attempt (the escalation ladder, off in production) are untouched. `LdpcDecoder::new` attaches no rule; only the two production construction sites (`Ft8Decoder::with_message_handler`, `decode_window`'s `ldpc_init`) do.
- **Switch.** `Ft8Config::bp_early_stop: bool`, default `true`, `serde(default)` so older serialized configs load with it on. It is not a station setting (`docs/CONFIG.md` has no LDPC knobs) and the thresholds are constants, not config: they are refit by measurement. `opt_profile --bp-early-stop off` is the A/B baseline.
- **Counters.** `decode_counters::Snapshot::bp_failed_iterations` sums the iterations each failed attempt actually ran. A failed escalation continuation adds only its own sweeps; its floor run already counted the floor. The ticket's 5,431,100 was `bp_not_converged x 100`, never a measured count. The `decode-counters` probe (`PANCETTA_BP_PROBE_OUT=<file>` on `opt_profile`) writes one line per attempt, `converged_at,c1,c2,...`, for refitting, and ends a complete capture with `end,<runs>`. A failed probe write makes the collector exit 1, and `scripts/bp_early_stop_refit.py` refuses a file with no end line or a wrong count (exit 2): such a file is a prefix of the runs.

**Refit.** Thresholds are `M_k + 1`, where `M_k` is the largest best-so-far count at checkpoint `k` among attempts that converged after `k`, under the checkpoint-only counting the decoder uses. Corpora: the 13 fixture recordings and three synthetic sets from `pancetta-research/examples/p585_synthetic_corpus.rs` (AWGN, ideal timing, truth in `truth.tsv`). Commands, from a clean checkout:

```
cargo build --release -p pancetta-ft8 --features decode-counters --example opt_profile
cargo run --release -p pancetta-research --example p585_synthetic_corpus -- --protocol ft8 --slots 40 --per-slot 14 --snr-min -24 --snr-max -10 --seed 20261226 --out /tmp/p585/synthA
cargo run --release -p pancetta-research --example p585_synthetic_corpus -- --protocol ft8 --slots 40 --per-slot 14 --snr-min -26 --snr-max -14 --seed 777 --out /tmp/p585/synthB
cargo run --release -p pancetta-research --example p585_synthetic_corpus -- --protocol ft4 --slots 40 --per-slot 8 --snr-min -20 --snr-max -8 --seed 4242 --out /tmp/p585/ft4
PANCETTA_BP_PROBE_OUT=/tmp/p585/fixture.probe target/release/examples/opt_profile --mode native --budgets unlimited --window production --threads 1 --bp-early-stop off --json /tmp/p585/fixture.json
#   same for synthA and synthB with --corpus <dir>, and ft4 with --protocol ft4 --corpus /tmp/p585/ft4
python3 scripts/bp_early_stop_refit.py --corpus fixture=/tmp/p585/fixture.probe --corpus synthA=/tmp/p585/synthA.probe --corpus synthB=/tmp/p585/synthB.probe --corpus ft4=/tmp/p585/ft4.probe --pool FT8=fixture,synthA,synthB --pool FT4=ft4
```

| `M_k (n later convergers)` | 10 | 15 | 20 | 25 | 30 | 40 | 50 | 60 | 75 |
|---|---|---|---|---|---|---|---|---|---|
| fixture (30,627 attempts) | 17 (27) | 11 (15) | 11 (11) | 11 (10) | 11 (9) | 11 (8) | 11 (8) | 11 (7) | none |
| synthetic A (119,455) | 23 (130) | 19 (77) | 14 (55) | 13 (47) | 11 (35) | 9 (13) | 9 (8) | 7 (6) | 7 (5) |
| synthetic B (128,605) | 28 (108) | 19 (66) | 14 (48) | 12 (39) | 12 (31) | 9 (23) | 9 (16) | 9 (12) | 9 (4) |
| FT8 pooled | 28 (265) | 19 (158) | 14 (114) | 13 (96) | 12 (75) | 11 (44) | 11 (32) | 11 (25) | 9 (9) |
| synthetic FT4 (182,375) | 19 (46) | 15 (30) | 15 (25) | 15 (18) | 15 (11) | 10 (6) | 10 (2) | 9 (2) | 4 (1) |

Shipped: FT8 `[(10, 29), (15, 20), (20, 15), (25, 14), (30, 13), (40, 12), (50, 12), (60, 12), (75, 10)]`, the pooled `M_k + 1`. Fitted for FT4 but not shipped: `[(10, 20), (15, 16), (20, 16), (25, 16), (30, 16), (40, 11), (50, 11), (60, 10), (75, 9)]`: the refit's `M_k + 1` except at 75, where the refit's 5 rests on one attempt and is 4 below research's 9, so the plan's rule keeps the safer 9. In sample both tables cut 0 converged attempts. Offline, the ladder saves 32.4 % of failed iterations on pooled FT8 and 39.4 % on FT4; with a 50-iteration ceiling on every failed attempt it would be at most 59.8 % on FT8 (the probe does not tag sweep trials, so that is an upper bound). Research's tables (fitted with counting every iteration) do not transfer: under checkpoint-only counting they would cut 74 converged FT8 attempts and 17 FT4 ones. The FT8 table applied to FT4 cuts 1.

**Gate evidence.** `python3 scripts/opt_gate.py run --same-build --base-args "--bp-early-stop off" --budgets unlimited,1000,250 --window production --repeat 3 --counters` (one binary, rule off versus on; synthetic sets add `--corpus <dir>`, FT4 adds `--protocol ft4` and `--budgets unlimited,800,250`), host `x86_64 linux, AMD Ryzen 9 5950X 16-Core Processor, 1 rayon worker`, shared with two to four other gate runs and builds, so CPU is noisy (about ±10 %). No row's budgeted loss line named a decode. That line lists only a decode present in every rule-off repeat and absent from every rule-on repeat at that budget, so it does not show a single run's drop; an identical-configuration control (no side arguments, one repeat) moved 72 → 71 at 1000 ms.

| Corpus, rule | Repeats | Unlimited lost / gained, max dSNR | CPU per window (median) | Failed iterations, rule off to on | Delivered at the middle budget (median) | Delivered at 250 ms (median) | Result |
|---|---|---|---|---|---|---|---|
| fixture (13), ladder + sweep ceiling 50 | 3 | 0 / 0, 0.00 dB | 1334 → 798 ms (−40.2 %) | 2,698,800 → 1,248,600 (46.3 %) | 1000 ms: 72 → 74 | 69 → 70 | PASS |
| synthetic A (40), ladder + ceiling 50 | 3 | 0 / 0, 0.00 dB | 1797 → 1061 ms (−41.0 %) | 11,322,300 → 5,420,575 (47.9 %) | 1000 ms: 375 → 375 | 361 → 367 | PASS |
| synthetic B (40), ladder + ceiling 50 | 3 | 0 / 0, 1.25 dB | 1951 → 1158 ms (−40.7 %) | 12,403,600 → 5,874,330 (47.4 %) | 1000 ms: 256 → 256 | 254 → 255 | **FAIL**: `CQ N9JEA LP77` +1.25 dB |
| **fixture (13), ladder only (shipped)** | 3 | 0 / 0, 0.00 dB | 1143 → 885 ms (−22.6 %) | 2,698,800 → 1,716,325 (63.6 %) | 1000 ms: 72 → 72 (range 71-74 → 72-75) | 69 → 68 (range 67-70 → 68-71) | PASS |
| **synthetic A (40), ladder only (shipped)** | 1 | 0 / 0, 0.00 dB | 1446 → 1408 ms (−2.6 %, one run beside a workspace build: not a CPU measurement) | 11,322,300 → 7,793,575 (68.8 %) | 1000 ms: 373 → 375 | 360 → 360 | PASS |
| **synthetic B (40), ladder only (shipped)** | 1 | 0 / 0, 0.00 dB | 1574 → 1482 ms (−5.9 %, one run beside a workspace build: not a CPU measurement) | 12,403,600 → 8,359,055 (67.4 %) | 1000 ms: 256 → 256 | 253 → 254 | PASS |
| synthetic FT4 (40), ladder only (not shipped) | 3 | 0 / 0, 0.00 dB | 2290 → 1454 ms (−36.5 %) | 17,731,600 → 10,750,700 (60.6 %) | 800 ms: 176 → 179 | 173 → 173 | PASS |

The shipped rule's fixture run, verbatim key lines: `lost 0  gained 0  shared 214: max |dSNR| 0.00 dB, max |dfreq| 0.00 Hz`; `CPU (median run)  1143 ms  885 ms  -22.6%`; counters base `not converged: 26988`, `failed iterations: 2698800`, head `not converged: 26988`, `failed iterations: 1716325`; `== 1000 ms ==` delivered `base 71/72/74  head 72/72/75`, `lost (in every base run, in no head run): none`; `== 250 ms ==` delivered `base 67/69/70  head 68/68/71`, `lost ... none`; `RESULT: PASS`.

**Bars missed, recorded rather than tuned.** With the ceiling dropped, failed iterations on the rule-on side are 63.6 % of the rule-off side on the fixtures (60.6 % on FT4), so the ticket's "at most half" (2,700,000 of 5,431,100) is not met in this container; the ceiling met it (46-48 %) but moved a decode. The 250 ms median moved 69 → 68 within overlapping run ranges with no lost decode; the 1000 ms median held at 72. The ticket's projected +1-2 % delivered at 1000 ms appeared only with the ceiling (72 → 74). Closing the gap needs either a sweep-trial ceiling refit on probe data tagged by path (the probe does not record which path ran an attempt) or a decision that a whole-dB SNR move on a sweep-recovered decode is acceptable; neither is taken here.

**Against the base commit.** `opt_gate.py run --base <rev>` copies the head's collector into the base worktree, and the head collector names PAN-585 library items (`Ft8Config::bp_early_stop`, the probe, `bp_failed_iterations`) that an older base lacks, so the first validation's `--base 244780d` run failed to build (E0425, E0560, E0609). The gate now reads the base's `decode_counters.rs`. When it has none of the PAN-585 API (no `bp_failed_iterations`, no `PROBE_END`), the gate builds the same collector sources with `cargo rustc ... -- --cfg opt_profile_pre_pan585`; when it has only part (an unmerged PAN-585 commit), the gate refuses the base with exit 2 rather than drop a switch the base has. The cfg leaves those items out. The collector id is unchanged, and the base run records `bp_early_stop` and `bp_failed_iterations` as `null`. With it, `python3 scripts/opt_gate.py run --base 244780d18b9fe28dbe0f65e1f51abe45be594e8e --budgets unlimited,1000 --window production --repeat 1 --counters` against the working tree (which also carries PAN-586 and PAN-587 from main, so its CPU change is not PAN-585's alone) exits 0: unlimited `lost 0  gained 0  shared 214: max |dSNR| 0.00 dB, max |dfreq| 0.00 Hz`, reference/native/delivered 66/73/75 on both sides, CPU 1329 → 884 ms, head `failed iterations: 1716325`; at 1000 ms delivered 72 → 74 with an empty loss line; `RESULT: PASS`. Before that fix the base's own collector ran three times on the fixtures (production window, budgets 0,1000,250, one worker) and a stdlib script compared its unlimited sets with the same-build sides: base commit against rule off, identical reference (66), native (73) and delivered (75) sets, 0.00 dB, CPU 1336 against 1334 ms per window, so the rule-off side is the base decoder; base commit against the rule-on side of the ceiling run, also identical, 0.00 dB.

**Rejected rules** (research phase, 13 fixture recordings and synthetic sets):

- A global iteration cap. It loses no fixture decode but moves `CQ RT4S LO36` by 0.72 dB at cap 50 and 2.33 dB at cap 25, failing the gate's 0.1 dB limit before any decode is lost; cap 25 on synthetic set A loses 2 true decodes and moves 2 by 7.8 and 8.7 dB. The ticket's own Pi 5 table shows cap 50/25 losing 2-4 decodes at unlimited.
- The existing parity threshold (stop at iteration 25 when more than 30 checks are unsatisfied). It cuts 0.17 % of failed attempts here: failed attempts and late convergers both sit at 4-20 unsatisfied checks at iteration 25.
- Stall rules (stop when the unsatisfied count stops falling). At equal saving they cut as many late convergers as a cap of equal value.
- An FT4 sweep ceiling (50 or less) and the FT8 table on FT4 (moves a true FT4 decode by 10.46 dB end to end).

**Off-air replay and the FT4 decision (PAN-655, 2026-12-27).** No container holds these corpora, so the replay ran on the maintainer's machines at `56eff492`, rule off against rule on, with the FT4 table above attached to FT4.

| Check | Rule off | Rule on | Result |
|---|---|---|---|
| FT8, 40 off-air windows, unlimited | 882 | 882 | 0 lost, 0.00 dB |
| FT8, 1000 ms and 250 ms (medians) | 881, 787 | 882, 807 | no drop |
| FT8 failed iterations | 11,129,900 | 6,955,535 | −37.5 % |
| FT4, 60 off-air slots, unlimited, delivered | 312 | 312 | no drop |
| FT4, unlimited, native pass | 296 | 295 | **1 lost** |
| FT4 failed iterations | 24,980,700 | 15,255,790 | −38.9 % |
| Hard-200 recall, merge base against head | 5,438 of 9,094 | 5,436 | 2 fewer |
| Raspberry Pi 5, FT8 native, unlimited | 854, 3,659 ms CPU | 854, 2,858 ms CPU | 0 lost, −21.9 % CPU |

- **FT4 ships with no rule.** Its table was fitted on synthetic signals only. Off air it cut 102 of 5,192 attempts that would have converged (2.0 %), including attempts at 28 and 29 unsatisfied checks at iteration 10 that converge at iterations 16 and 58. The FT8 table cut 2 of 5,417 (0.04 %). `bp_early_stop_rule_for` returns `None` for FT4, so FT4 decodes as it did before PAN-585. PAN-658 refits the FT4 table on off-air attempts.
- **FT8 ships as measured.** The owner accepted the 2 fewer hard-200 decodes and the failed-iteration ratio above the ticket's "at most half" (PAN-657).
- **Baseline.** The ticket's 861 decodes could not be reproduced: the ticket's own commit also gives 882 on these 40 windows.

Commands, for a later refit:

- The 40-window off-air FT8 corpus: `python3 scripts/opt_gate.py run --corpus /Volumes/data/pancetta-corpus --budgets unlimited,1000,250 --window production --repeat 5 --counters`, and the same with `--same-build --base-args "--bp-early-stop off"` for the failed-iteration ratio.
- The off-air FT4 corpus: `python3 scripts/opt_gate.py run --same-build --base-args "--bp-early-stop off" --protocol ft4 --corpus /Volumes/data/pancetta-corpus/ft4/20m_20261220_15 --budgets unlimited,800,250 --window production --repeat 3 --counters`. It measures a rule only once FT4 has one again.
- The hard-200 scorecard, with its WAV corpus installed: in a checkout of each revision run `cargo run --release -p pancetta-research --bin eval -- --tier curated-hard-200 --mode ft8 --output <rev>.json`, then `cargo run --release -p pancetta-research --bin compare -- base.json head.json`. (`scripts/live_recall.py` takes a live-air manifest and rejects the curated one.)
- A Raspberry Pi 5: `cargo build --release -p pancetta-ft8 --features decode-counters --example opt_profile`, then `target/release/examples/opt_profile --mode native --corpus /Volumes/data/pancetta-corpus --budgets unlimited,1000,250 --window production --threads 1 --bp-early-stop off --json off.json` and the same with `--bp-early-stop on --json on.json`. The feature puts the counters in the JSON; the collector has no `--counters` flag (that flag is `opt_gate.py`'s).
- Refit for any corpus whose gate fails: run the collector with `PANCETTA_BP_PROBE_OUT=<file> --bp-early-stop off` over it and pass the log to `scripts/bp_early_stop_refit.py` with the existing corpora, then ship the pooled `M_k + 1`. A probe log without its `end,<runs>` line is incomplete and the refit refuses it.

Synthetic signals are AWGN with ideal timing. Real fading and interference shift the late-converger tail the thresholds depend on, so a new table needs the off-air checks before it ships.

## The TX-worker integration tests run in their own CI job (PAN-615, 2026-12-26)

The required `CI` check finishes when its slowest lane does, and that lane was
the serial `Workspace Check` job. On the 14 green pull_request and merge_group
runs measured from 2026-12-18 to 2026-12-26 it took 23.3-28.3 min; on the
ticket's runs 51705430377 and 51708943311 it took 28.7 and 29.9 min. Its two
`--features test-harness` steps, "Real TX worker integration tests" and "Real
TX worker integration clippy", took 11.3-13.4 min of that, mostly the wall
time of `coord_sim`'s slot clock. The slowest `Workspace Tests (n/4)` partition
took 18.7-22.3 min. Every PR push and every merge-queue entry waited for
`Workspace Check`. The repository is public, so this is wall-clock and queue
latency, not runner cost.

- **A new job beside `workspace-check`.** `workspace-tx-integration`
  (`Workspace TX Integration`) runs the two steps under their original names,
  with byte-identical commands. It shares `workspace-check`'s `needs: [changes,
  codex-clean]`, its `if:` (with `always()` and the PAN-367
  `merge_group_verified != 'true'` term), `runs-on: ubuntu-24.04`, its `env`,
  its first five steps (the explicit codex-clean failure step, checkout,
  `Free disk space`, apt, the 1.98.0 toolchain) and its toolchain step. It has
  its own rust-cache key, `workspace-tx-integration-ubuntu-24.04`, saved on
  `main` only. It joins the `ci` aggregator's `needs`, so a failure in either
  step fails the required `CI` check.
- **Why a job this time.** PAN-516 chose "a step, not a job" because its steps
  finished off the critical path. These two steps were 41-51% of the lane that
  set the verdict. Without them, `Workspace Check` ended 3.8-9.3 min before the
  slowest partition on the 13 ordinary runs measured (run 51877591098, which
  waited 90 min on the Codex gate, is excluded). The projected new job also
  ended before that partition in 13 of 13 runs, by 0.5-3.7 min. The projected
  verdict moves from 23.8-30.7 min to about 19.2-24.1 min after the first job
  starts.
- **The PAN-367 proof needs the new job too.** A push to `main` skips the heavy
  lanes only when its merge-group run has `Workspace Check` `success`, at least
  one `Workspace Tests (n/4)` `success` and `Workspace TX Integration`
  `success`. The proof matches the new job by exact display name. A merge group
  whose TX integration job failed, was skipped or is absent leaves
  `verified=false`, and the push runs the heavy lanes. There is no mixed-version
  window: a push looks up the merge-group run of its own SHA, and that run
  executed the same `ci.yml`.
- **`Free disk space` stays in the new job.** A local build of the two targets
  peaked at 4.4 GB of `target/`, far below the runner disk, so the step is a
  margin rather than a need. Keeping it keeps the five-step lockstep with the
  other heavy lanes. If the new job becomes the slowest lane, dropping this
  step from it is the first lever; that change relaxes the TX lockstep in
  `test-ci-nextest.sh` to steps 0, 1, 3 and 4.
- **Cache budget.** The Actions cache held 10.34 GB in 22 caches, so GitHub
  already evicts least-recently-used caches. One lockfile generation holds
  about 1.7 GB on Linux; the new job adds one more cache per generation.
  Eviction removes older generations first, and every PR restores the current
  one, so it stays warm.
- **The first runs are cold.** The PR's own run and its merge-group run build
  the new job without a cache. The first push to `main` after merge writes the
  cache, because `ci.yml` is a cache-key input and that push runs every heavy
  lane.
- **Post-merge check, not a merge condition.** On the next three green PR runs
  after merge, the `CI` check completes within 24 min of the first job's start,
  and `Workspace TX Integration` ends no later than the slowest partition. The
  PAN-615 plan's AC8 script reads both from `gh api
  repos/HagaleTechnologies/pancetta/actions/runs/<id>/jobs`. If the new job is
  the slowest lane, drop `Free disk space` from it first. The merge condition is
  narrower: in the PR's own run, `Workspace Check` finishes before the slowest
  `Workspace Tests` partition.

Offline coverage, run by `research-scan-tests`:
`scripts/ci/test-ci-nextest.sh` pins the lockstep, the cache key, the two
steps' names and commands after the cache step, the absence of
`continue-on-error`, and the aggregator lane list.
`scripts/ci/test-ci-cargo-coverage.sh` pins each command to exactly one run in
the workflow, the cache-job set, the aggregator `needs` and the new job's
`needs` and `if:`. `scripts/ci/test-ci-merge-group-scope.sh` evaluates the new
job's `if:` across the 11-event truth table. `scripts/ci/test-ci-merge-group-verified.sh`
adds the cases `tx-failed`, `tx-skipped` and `tx-missing`, each of which must
leave `verified=false`.

The PAN-516 section above says Linux compiles the two `test-harness` targets
in `workspace-check`; since PAN-615 that is `workspace-tx-integration`.
