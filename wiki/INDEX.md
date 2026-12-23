# pancetta wiki index

<<<<<<< HEAD
- [What will bite you about the decode history?](pages/decode-history.md) — PAN-567: hook the producer side because `ft8_to_tui_tx` also carries WSJT-X decodes; `record` never waits; a writer thread reaches a test log capture only through dispatcher propagation; `/dev/full` fails the rollback with EINVAL; the CONFIG.md Notes-cell identifier rule.
=======
- [What will bite you about the cqdx spot feed into DX Hunter?](pages/cqdx-spot-feed.md) — PAN-562: the TUI sender lives on the coordinator and needs `start_pipeline` first; `rarity` is 0.5 for an unseen call; `try_recv` not `recv_timeout` in a current-thread test; one row per call; `mode: None` admits CW/SSB rows that Space refuses.
>>>>>>> 84b7998011b80a17d2f5a3b26e9159084cdf7e3e
- [What will bite you about the manual busy hold?](pages/manual-busy-hold.md) — PAN-572: third-party decodes never reach a QSO, so the hook sits before `find_qsos_for_message`; the shared busy rule counts RR73 as busy, so the hold adds `is_closing_payload`; the CONFIG.md Notes-cell identifier rule.
- [What will bite you about the shared radio vocabulary?](pages/shared-radio-vocabulary.md) — PAN-330: grid shape versus validity (`ZZ99`), decoded versus packable CQ modifiers (`12` vs `ABCD`), the one band table with the ADIF case adapter, and callsign identity for directed decodes.
- [pancetta — what is this and where do things live?](pages/overview.md) — pancetta is an autonomous FT8/FT4 ham-radio station in Rust: it decodes,
- [How do operating modes (FT8/FT4/FT2, Hound) work?](pages/modes.md) — pancetta runs a single station-wide operating mode — FT8, FT4, or FT2 — chosen
- [How does the QSO engine work and why is it shaped this way?](pages/qso-engine.md) — The QSO engine is the state machine in `pancetta-qso` that advances a contact
- [How does remote operation work and why is it shaped this way?](pages/remote-operation.md) — Remote operation is two separate, default-OFF subsystems: a **read-only
- [How does TX scheduling work and why is it shaped this way?](pages/tx-scheduling.md) — TX scheduling is WSJT-X-style and driven by *slot parity*: every decoded frame
- [Why the config-merge guardrail, hardware tiers, and decoder budgets?](pages/config-and-platform.md) — This covers three platform decisions: hand-written `ConfigSection::merge_with`
- [Why is pancetta written in Rust?](pages/language-rust.md) — pancetta is written in Rust (ADR-001, Accepted). It was chosen for memory safety
- [Why is QSO logging ADIF-first with opt-in per-QSO uploads?](pages/logging-uploads.md) — QSO logging is an ADIF-first hybrid: `~/.pancetta/qsos.adi` is the durable,
- [Why is the TUI shaped the way it is?](pages/tui.md) — The TUI was redesigned (2026-07-03) into four task-focused activity views
- [What will bite you about the additive-only remote gateway?](pages/additive-only-gateway.md) — The remote gateway is wired **additive-only**: every feed to it is a *new* bus
- [What will bite you about audio channel framing into the DSP stage?](pages/audio-channel-framing.md) — every buffer on `audio_to_dsp_tx` is interleaved frames, not mono; DSP de-interleaves against `[audio] input_channels` and a mono producer silently halves the effective sample rate; stub audio paces near real time only with `input_channels = 1` and `buffer_size = 4096`; the decimation stage after the channel split resets with every destructive buffer flush and the FIR arm's 15-sample group delay is compensated at the window anchor (PAN-320).
- [What will bite you about the armed-TX gate?](pages/fail-closed-arm-gate.md) — The remote-TX arm gate **fails CLOSED**: on a poisoned lock (or any verify
- [What will bite you about the half-duplex parity rule?](pages/parity-rule.md) — FT8 is deaf while transmitting, so **every concurrent active QSO must transmit
- [What will bite you about measuring impulsiveness on real recordings?](pages/impulsiveness-metric.md) — a slot-global median is fooled by level drift, per-bin metrics by dense bands, and edge-truncated windows by next-slot onsets; PAN-162's instrument uses a 25-block in-slot local median at 3×.
- [What will bite you about the DXCC entity resolver?](pages/dxcc-entity-lookup.md) — PAN-284: rows carry `offline_entity` and `lookup_need` receives it, so never resolve inside a frame; the `AH` safety net is reachable; the generator lives in `pancetta-core/scripts/`.
- [What will bite you about local-logbook needed and ATNO?](pages/local-logbook-needs.md) — PAN-347: `display_needed_atno` is the cqdx-only wire answer and the TUI uses `needed_atno_shown`; `lookup_need` takes the entity and mode it is given; the local log availability flag is never reset.
- [What will bite you about retrying a failed decode candidate?](pages/candidate-retry.md) — a retry must bypass the soft combiner (no double-counted audio, no evicted bucket), check the budget before it starts, and is not cheap: retrying every failed candidate doubled PAN-155's unlimited eval time.
- [What will bite you about the Serena project config?](pages/serena-project-config.md) — `.serena/project.yml` gives catalyst-dev agents real symbol search; activation rewrites the file in place if it sees a legacy schema key, so the committed config already uses the current key names.
- [What's the PR review convergence policy?](../docs/DECISIONS/2026-08-07-pr-review-convergence-policy.md) — Four-tier round schedule per reviewer: rounds 1-5 fix everything, 6-15 ticket new P2-or-lower, 16-25 ticket P1 too unless critical/blocking, round 25 is a hard stop — so PRs converge instead of oscillating.

- [What can invalidate a timing-history experiment?](pages/timing-history.md) — fresh slot clocks, native timing coordinates, and missing baseline truth.
- [What will bite you about receive overload attenuation?](pages/receive-overload-guard.md) - raw capture provenance, confirmed PTT-off and gain reservations.
- [What can invalidate a receive-gain experiment?](pages/receive-gain-sweep.md) — source-slot gain epochs, coordinator-owned restoration and conservative TX-parity skips.
- [What will bite you about macOS microphone approval?](pages/macos-microphone-approval.md)

- [What will bite you about silent audio-output recovery?](pages/audio-output-recovery.md) — PAN-295: the watchdog's dead latch survives a reopen, so retries run on the policy's own clock; a reopen result never unmutes; the 3-per-10-min budget survives recovery and manual picks.
- [What will bite you about shutdown PTT-off?](pages/shutdown-ptt-off.md) — PAN-277: enqueue versus unkey, drain ordering, and direct-client timeouts.
- [What will bite you about out-of-line test modules?](pages/out-of-line-test-modules.md) — PAN-326: `#[path]` is relative to the declaring file's directory (`qso_manager/tests/` from `qso_manager.rs`, `tests/` from `mod.rs`), `include_str!` resolves from the test file, and renaming a test module renames its tests.
- [What will bite you about WSJT-X decode ingest?](pages/wsjtx-decode-ingest.md) — PAN-381: the dial comes only from WSJT-X's Status (never a 14.074 fallback); external decodes reach only `ft8_to_tui_tx`, never the bus; Space and Callers Enter are gated by dial (PAN-443); `try_send` and a 250-per-15 s budget protect the native decoder's blocking send; own-Id echo and a free-text callsign guard.
- [What will bite you about the plain front end?](pages/plain-front-end.md) — PAN-571: the BEL write stays in `TuiRunner`, never in `App::apply_message`; a `spawn_blocking` stdin reader holds exit open; the per-slot Autonomous status repeats; stations alternate periods, so lists span three; `h` is not a halt; presence only from typed lines.
