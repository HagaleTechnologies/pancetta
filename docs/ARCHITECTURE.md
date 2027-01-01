# Pancetta Architecture

Pancetta is an autonomous FT8 ham radio station written as a 14-crate Cargo workspace.
What each capability has been proven to do: [README › Capability status](../README.md#capability-status).
The coordinator orchestrates a real-time pipeline from audio input through FT8 decode,
autonomous decision-making, and transmission — completing full CQ-to-73 QSO exchanges
without operator intervention.

---

## Crate Dependency Graph

```
Layer 0 — no internal deps (except the PAN-340 note below: config → hamlib's
         pure model resolver, itself core-only):
  pancetta-core    — shared types, error handling, offline DXCC entity resolver
  pancetta-audio   — real-time audio I/O (cpal + ringbuf)
  pancetta-dsp     — 48 kHz → 12 kHz anti-alias FIR decimator (PAN-320)
  pancetta-config  — configuration loading and validation; the file watch
                      live-applies selected autonomous policy, TX timing,
                      receive gain presets and remote-access consent and
                      revocations (operational reload unreleased)
  pancetta-agent   — remote-TX security: arm gating, session binding

Layer 1 — depends on core/ft8:
  pancetta-ft8     — FT8 encoder/decoder/modulator/OSD (depends on core)
  pancetta-protocol — remote-operation wire protocol (depends on core)
  pancetta-qso     — QSO management, priority scoring, autonomous operator
  pancetta-hamlib  — Hamlib CAT/PTT via a rigctld TCP client (native FFI removed)
  pancetta-dx      — DX cluster + PSKReporter (upload and heard-by query) + per-QSO logbook upload
                      (ClubLog/QRZ/LoTW via TQSL/eQSL/Wavelog)
  pancetta-cqdx    — cqdx.io HTTP client, cache, types
  pancetta-tui     — terminal UI (ratatui); depends on pancetta-core,
                      pancetta-config and, as of #164, pancetta-qso (read-only
                      use of PriorityScorer/WorkedStationLookup to score DX
                      Hunter rows — confirmed non-cyclic, pancetta-qso has no
                      dependency back on pancetta-tui)
                      It also holds the `--plain` line-by-line front end
                      for screen readers (PAN-571, `pancetta-tui/src/plain.rs`).
  pancetta-research — local-only decoder harness (depends on ft8 + qso);
                      excluded from CI except a non-required compile-only
                      check lane (PAN-372)

  PAN-340: pancetta-config also depends on pancetta-hamlib (path dependency,
  default features off) for one thing only — the pure offline
  `rig.model` resolver over the vendored Hamlib catalog
  (pancetta-hamlib/src/model_catalog.rs). Config validation never constructs
  a client, spawns a process or queries a daemon; the dependency adds no
  cycle because pancetta-hamlib depends only on pancetta-core.

Layer 2 — orchestrator:
  pancetta         — coordinator, message bus, runtime (depends on all above)
```

All Rust except the vendored C ft8_lib decoder; no REST API. Remote access is the opt-in WebSocket gateway, the station agent, and WSJT-X UDP.

---

## End-to-End Data Flow

```
Audio In (USB codec, 48kHz stereo)
  |
  v
pancetta-audio  (AudioManager, cpal + ringbuf)
  | raw f32 samples via crossbeam channel
  v
Coordinator DSP worker (coordinator/dsp.rs)  — left channel (channel 0) only
  | decimate 4:1 -> 12kHz mono: every 4th sample (subsample, the default) or,
  | with [audio] decimation_antialias_filter = true (48 kHz only), the
  | pancetta-dsp 31-tap unity-gain FIR anti-alias decimator (PAN-320)
  | FT8 slot-aligned 12.64-second base capture windows, with configured lead-in
  | (the PAN-393 raw48 capture taps this stage pre-decimation, unfiltered)
  v
pancetta-ft8  (Ft8Decoder)
  | LDPC decode, OSD, AP injection -> Vec<DecodedMessage>
  v
Coordinator  (pipeline.rs)
  | routes decoded messages
  |------> pancetta-tui  (waterfall, band activity, DX hunter)
  v
pancetta-qso  (AutonomousOperator + PriorityScorer)
  | score stations, pick best, generate response message
  v
pancetta-ft8  (Ft8Encoder)
  | encode -> 8-GFSK modulate -> f32 audio samples
  v
pancetta-audio  -> Audio Out (USB codec)
  |
pancetta-hamlib -> PTT control via rigctld (Yaesu FTdx10)
```

This diagram is FT8-specific. The receive stage is the coordinator-owned
`pancetta/src/coordinator/dsp.rs`: it downmixes capture frames to mono and
subsamples every Nth sample to 12 kHz (4:1 at the default 48 kHz input; FT8
sits well below the 6 kHz Nyquist, so the earlier FIR bandpass was removed).
Its only use of `pancetta-dsp` is that crate's single component, the opt-in FIR
decimator above (`decimation::DecimationFilter`); PAN-624 deleted the crate's
unused pipeline, filters, AGC, ring buffer and resampler.

Each FT8 slot is 15 seconds. The pipeline must decode and decide within the slot boundary.
Multi-stream TX is supported: N simultaneous FT8 signals can be encoded into a single slot
at different audio frequencies.

---

## Coordinator

The coordinator lives in `pancetta/src/coordinator/` and is decomposed into submodules:

<!-- coordinator-modules:start -->
| File | Role |
|---|---|
| `adif_backup.rs` | Changed startup ADIF snapshots and independent retention. |
| `alerts.rs` | Decode and station-health alert evaluation and bell/ntfy/webhook deliveries. |
| `alerts/` | Decode and station-health alert evaluation and bell/ntfy/webhook deliveries. |
| `audio.rs` | Audio component startup. |
| `audio/` | Audio component startup. |
| `audio_recovery.rs` | Pure recovery decisions for the audio thread. |
| `audio_recovery/` | Pure recovery decisions for the audio thread. |
| `autonomous.rs` | Autonomous operator component. |
| `autonomous/` | Autonomous operator component. |
| `band_hop.rs` | Autonomous band-hop config mapping and the gated hop executor (PAN-385). |
| `band_hop/` | Autonomous band-hop config mapping and the gated hop executor (PAN-385). |
| `clock_monitor.rs` | Live-session clock-skew monitor (PAN-114). |
| `config_reload.rs` | Applying saved config edits: live security fields, restart list. |
| `config_reload/` | Applying saved config edits: live security fields, restart list. |
| `contest.rs` | Durable contest scoring refresh. |
| `cqdx.rs` | cqdx.io bridge startup and its pollers; feeds DX Hunter (PAN-562). |
| `decode_clock_hint.rs` | Display-only clock-or-audio-delay hint from decode timing (PAN-578). |
| `decode_clock_hint/` | Display-only clock-or-audio-delay hint from decode timing (PAN-578). |
| `decode_history.rs` | Monthly WSJT-X style ALL.TXT decode and TX history with retention (PAN-567). |
| `decode_history/` | Monthly WSJT-X style ALL.TXT decode and TX history with retention (PAN-567). |
| `desense.rs` | Window-based evidence for TX-induced receive desense. |
| `dsp.rs` | Receive audio downmix, subsampling, decode windows and waterfall. |
| `dsp/` | Receive audio downmix, subsampling, decode windows and waterfall. |
| `dx_cluster.rs` | DX cluster component. |
| `effort.rs` | Decode-effort preset to wall-time budget mapping. |
| `ft8.rs` | FT8 decoder component startup. |
| `ft8/` | FT8 decoder component startup. |
| `gain_sweep.rs` | Receive-gain experiment measurements and inference (PAN-244). |
| `gain_sweep/` | Receive-gain experiment measurements and inference (PAN-244). |
| `gain_sweep_runtime.rs` | Coordinator runtime driving the receive-gain experiment. |
| `hamlib.rs` | rigctld TCP client: poll loop, watchdog, SWR metering, gain transactions. |
| `hamlib/` | rigctld TCP client: poll loop, watchdog, SWR metering, gain transactions. |
| `health.rs` | Health checks, panic counting, audit-log retention, supervisor restart policy. |
| `health/` | Health checks, panic counting, audit-log retention, supervisor restart policy. |
| `heard_by.rs` | PSKReporter heard-by query task: who reports our signal, display only (PAN-569). |
| `heard_by/` | PSKReporter heard-by query task: who reports our signal, display only (PAN-569). |
| `lotw_activity.rs` | LoTW user-activity refresh and marker table, display only (PAN-575). |
| `lotw_activity/` | LoTW user-activity refresh and marker table, display only (PAN-575). |
| `mod.rs` | ApplicationCoordinator: component lifecycle and startup sequencing. |
| `mode_dial.rs` | Standard FT8/FT4 dial matching, mode-switch retune and startup dial check (PAN-532). |
| `n1mm_udp.rs` | N1MM Logger+ contactinfo UDP broadcast of logged QSOs (PAN-382). |
| `n1mm_udp/` | N1MM Logger+ contactinfo UDP broadcast of logged QSOs (PAN-382). |
| `pipeline.rs` | Decode-pipeline crossbeam channel wiring and startup. |
| `psk_reporter.rs` | PSKReporter component. |
| `ptt_line.rs` | Serial RTS PTT line and the `LineKeyedRig` wrapper that keys it (PAN-357). |
| `ptt_line/` | Serial RTS PTT line and the `LineKeyedRig` wrapper that keys it (PAN-357). |
| `qrz_lookup.rs` | Interactive, session-cached QRZ station lookups. |
| `qrz_lookup/` | Interactive, session-cached QRZ station lookups. |
| `qso.rs` | QSO state-machine component and ADIF/SQLite persistence wiring. |
| `qso/` | QSO state-machine component and ADIF/SQLite persistence wiring. |
| `qso_ended.rs` | Live terminal QSO events for rig-api v1.5 (PAN-534). |
| `qso_ended/` | Live terminal QSO events for rig-api v1.5 (PAN-534). |
| `qso_filter.rs` | QSO partner band-collapse filtering (hb-229). |
| `qso_logged.rs` | Live per-destination QSO upload events for rig-api v1.5 (PAN-530). |
| `qso_logged/` | Live per-destination QSO upload events for rig-api v1.5 (PAN-530). |
| `qso_upload_status.rs` | Registry of per-QSO upload results for the TUI (PAN-344). |
| `raw_capture.rs` | Timed raw 48 kHz capture, one WAV per FT8 slot (PAN-393). |
| `readiness.rs` | Coordinator side of the TUI readiness strip (PAN-89). |
| `readiness/` | Coordinator side of the TUI readiness strip (PAN-89). |
| `receive_overload.rs` | Receive-window overload policy and bounded ATT transactions. |
| `remote_gateway/` | Local read-only WebSocket gateway (Panino). |
| `replay.rs` | Replay mode: listing recorded WAVs and feeding decode windows. |
| `replay/` | Replay mode: listing recorded WAVs and feeding decode windows. |
| `restart_budget.rs` | Reconnect/restart backoff and restart budgets. |
| `rig_control_off.rs` | Fail-closed TX mute while rig control is off without a dev opt-in (PAN-617). |
| `service_notify.rs` | systemd READY/WATCHDOG/STOPPING notifications driven by completed health passes (PAN-335). |
| `session_state.rs` | Session choices (TX-frequency mode, effort preset) restored at startup (PAN-270). |
| `session_state/` | Session choices (TX-frequency mode, effort preset) restored at startup (PAN-270). |
| `shutdown.rs` | Graceful shutdown, task join and direct rigctld PTT-off budgets. |
| `slot_clock_driver.rs` | Publishes the shared slot clock's step events every 250 ms (PAN-358). |
| `slot_clock_driver/` | Publishes the shared slot clock's step events every 250 ms (PAN-358). |
| `spot_call.rs` | Space on a network spot: QSY to its dial and call (PAN-287). |
| `station_agent/` | Station agent component (remote operation, Noise transport). |
| `swr_guard.rs` | SWR protection trip logic (PAN-251). |
| `target_guard.rs` | Resolve-time private-target guard for operator-written URLs (PAN-361, PAN-570). |
| `tests/` | Out-of-line unit tests of the coordinator module itself. |
| `tier.rs` | Hardware-tier auto-classification at startup. |
| `tier/` | Hardware-tier auto-classification at startup. |
| `tui_relay.rs` | TUI relay and command forwarding. |
| `tui_relay/` | TUI relay and command forwarding. |
| `tx.rs` | TX worker scheduling, playback and PTT gates. |
| `tx/` | TX worker scheduling, playback and PTT gates. |
| `tx_drive.rs` | Live TX audio drive in dB, bounded by floor and ceiling, applied to FT and Tune audio (PAN-438). |
| `tx_drive/` | Live TX audio drive in dB, bounded by floor and ceiling, applied to FT and Tune audio (PAN-438). |
| `tx_halt.rs` | Station-wide TX halt shared by emergency stop and SWR trip. |
| `tx_halt/` | Station-wide TX halt shared by emergency stop and SWR trip. |
| `tx_indicator.rs` | Title-bar TX badge: forwards TX edges and reconciles them against the keyed level each relay health tick (PAN-635). |
| `tx_indicator/` | Title-bar TX badge: forwards TX edges and reconciles them against the keyed level each relay health tick (PAN-635). |
| `tx_log.rs` | Durable TX log, one JSON line per keyed frame (PAN-122). |
| `tx_log/` | Durable TX log, one JSON line per keyed frame (PAN-122). |
| `tx_meter.rs` | TX power and ALC readback while keyed, and the ALC overdrive warning (PAN-291). |
| `tx_meter/` | TX power and ALC readback while keyed, and the ALC overdrive warning (PAN-291). |
| `tx_outcome.rs` | Single reporting point for TX frame outcomes (PAN-279). |
| `upload_outbox.rs` | Persistent pending-upload worker with per-destination retry lanes (PAN-57). |
| `upload_outbox/` | Persistent pending-upload worker with per-destination retry lanes (PAN-57). |
| `util.rs` | Linear resampling for WAV playback. |
| `wav_playback.rs` | WAV file playback for offline testing. |
| `wsjtx_dt.rs` | FT8 decode DT conversion for WSJT-X-compatible outputs (PAN-656). |
| `wsjtx_dt/` | FT8 decode DT conversion for WSJT-X-compatible outputs (PAN-656). |
| `wsjtx_udp/` | WSJT-X-compatible UDP interop component. |
<!-- coordinator-modules:end -->

PAN-358: `pancetta_core::SlotClock` is the one time source for slot timing in the autonomous tick, the DSP decode-window cutter, the clock-skew monitor, the QSO watchdog, the queued-call TTL and the TX worker (PAN-484). The coordinator owns it over `active_slot_ns`, and `slot_clock_driver.rs` publishes its step events so the queued-call TTL task wakes on a step.

**Communication model**: crossbeam channels carry point-to-point data (audio samples,
decoded messages, waterfall frames). A `MessageBus` handles broadcast control events
(frequency changes, QSO state transitions, DX spots, health signals). A component that
must react to a bus message promptly waits on `DurableInbox::recv`, which every enqueue
and every durable park wakes (PAN-583); the other bus consumers poll with `try_recv`
and a short sleep. None may poll and yield in a loop: that keeps a core busy.

The core channel topology established in `pipeline.rs`:

```
audio_to_dsp_tx  ->  audio_to_dsp_rx   (Vec<f32>, bounded 100)
dsp_to_ft8_tx    ->  dsp_to_ft8_rx     (DecodeWindow, bounded 2)
ft8_to_tui_tx    ->  ft8_to_tui_rx     (RelayedDecode, bounded 500)
waterfall_tx     ->  waterfall_rx       (Vec<Vec<f32>>, bounded 100)
```

**`wsjtx_udp` component** (`pancetta/src/coordinator/wsjtx_udp/{mod.rs,codec.rs,ingest.rs}`) speaks
the WSJT-X-compatible UDP protocol for GridTracker/JTAlert/logger interop, following the
same disabled-drain / enabled-task lifecycle as `psk_reporter.rs`. It taps into the rest
of the coordinator additively, in three places: an FT8-decode fan-out tap in `ft8.rs`
(gated on a `wsjtx_enabled: Arc<AtomicBool>`, mirroring the remote-gateway decode tap)
feeds live decodes out as `Decode(2)` messages and into a bounded retention ring used to
answer `Replay(7)`; a `QsoManager::subscribe()` broadcast subscriber — the third
subscriber alongside the ADIF writer and the upload subscriber — turns each completed
QSO into `QSOLogged(5)` + `LoggedADIF(12)`; and an inbound-dispatch gate on the same UDP
socket processes `Reply`/`HaltTx`/`Replay` requests only after they pass the fail-closed
source/consent checks described in `docs/DECISIONS/remote-operation.md` (a GridTracker
double-click becomes a `QsoMessage::StartQso { remote_origin: true }`, which routes
through the same `TxOrigin::Remote` arm-gating every other remote-TX path uses). A fourth
piece, the PAN-381 decode listener (`pancetta/src/coordinator/wsjtx_udp/ingest.rs`), binds
a separate receive-only loopback socket on `decode_listen`, learns a same-host WSJT-X's
dial from its `Status(1)` datagrams and turns each live `Decode(2)` into a `RelayedDecode`
tagged `DecodeOrigin::WsjtxUdp`. The supervisor tracks the listener as its own
`ComponentId::WsjtxDecodeListener` (degrade-only), apart from the companion's `WsjtxUdp`.
The outbound taps touch no existing `→Tui` send path.
The decode listener is the one exception: when `accept_decodes = true` it sends decodes
only on a clone of `ft8_to_tui_tx` (never the message bus, so the QSO engine, Autonomous,
PSKReporter and the remote gateway never see them); its only bus traffic is `remote.wsjtx`
diagnostics (bind, bind-failure, refusal and drop-summary lines), and with it off
`pancetta-tui` behavior stays byte-identical whether or not `[network.wsjtx_udp]` is
enabled.

The PSKReporter heard-by task (`pancetta/src/coordinator/heard_by.rs`, PAN-569, I49) is
display only. With `[network.psk_reporter.heard_by] enabled = true`, a live callsign and
no `--replay`, it fires on a 310 s timer and when the TUI sends
`TuiCommand::RefreshHeardBy` (the `Shift+Y` view opening, relayed through a
`tokio::sync::Notify`). Each fire checks `last_ptt_on_ms` and asks
`pancetta_dx::pskreporter::heard_by::HeardByClient` only within 30 minutes of a key-down;
the client holds PSKReporter's 300 s floor itself, failed attempts included. The task
computes distances from the station grid and writes a `HeardBySnapshot` into a shared
`Arc<Mutex<..>>` with a revision. The TUI relay sends `TuiMessage::HeardBy` on its 2 s
health tick only when that revision moved. The reports never touch the message bus,
scoring, power or any autonomous choice. The supervisor tracks the task as
`ComponentId::PskReporterHeardBy` (degrade-only, so a restart never forgets the floor).

The live FT8 decode loop records accepted timing in `decode_clock_hint.rs`. The relay snapshot evaluates station medians and applies SNTP precedence before the readiness strip renders the advisory warning.

---

## Key Abstractions

### `WorkedStationLookup` (pancetta-qso)

Trait interface used by `PriorityScorer` for synchronous station queries —
duplicate detection, recent-failure backoff, rarity and needed
DXCC/grid/ATNO checks (including per-band variants). It decouples scoring
logic from the coordinator's data sources. The real method set lives in the
source: `pancetta-qso/src/priority.rs`; the coordinator-side implementation
is `CachedStationLookup` (see below).

### `PriorityScorer` (pancetta-qso)

Takes a slice of `DecodedMessage` plus a `&dyn WorkedStationLookup`, returns a
priority-ranked station list. Scoring weights: needed DXCC > needed grid > POTA/SOTA
> rarity score > general activity. Applies duplicate suppression and failure backoff.
Configured via `pancetta-config`.

### `AutonomousOperator` (pancetta-qso)

`AutonomousOperator` answers scored CQs above `[autonomous].min_dx_score`
(default 0.3) and falls back to calling CQ after
`[autonomous].cq_after_idle_cycles` idle cycles (default 10). Hunt, CQ and
Hybrid are **not** configurable operator modes — there is no `mode` key (see
CONFIG.md's note on the keys that never existed). The runtime operating
states (`Hunting`, `CallingCq`, `InQso`, `ListeningForCollisions`, `Paused`)
are defined in `pancetta-qso/src/autonomous.rs` and are separate from the
TX-frequency Auto/Hold setting. Per-QSO progress is tracked by the
`QsoState` machine defined in `pancetta-qso/src/states.rs` (linked instead
of restated here). Completed exchanges are handed to the coordinator's QSO
persistence (below).

### `SmartFrequencyAllocator` (pancetta-qso)

Selects TX audio frequency for each new QSO using 7 soft-scored criteria:
avoid QRM from active signals, maintain minimum spacing between simultaneous TX streams,
prefer clear channels, align with band segment conventions. Enables parallel QSOs
within a single 15-second slot.

### TX Slot Scheduler (`pancetta/src/coordinator/tx/worker.rs`)

`TransmitRequest` carries an `Option<SlotParity>` set from the latched QSO metadata
(or `None` for unsolicited CQ); the scheduler picks the next opposite-parity slot and
uses silent-pad / cursor-offset to align audio to the slot boundary. Late-start
tolerance is governed by `[station].tx_late_max_ms` (default 3 000 ms). See
`docs/superpowers/specs/2026-04-27-dx-slot-aware-tx-design.md`. Audio is emitted
with silent samples padded in front (early case, `mstr < 500ms`) or with the
modulated waveform's cursor advanced (late case, `mstr <= tx_late_max_ms` — the
worker reserves the unconditional coalesce window + safety margin below the cap
when accepting a same-slot late start, so the effective same-slot window is
~1.7s at the default; the raw cap remains the key-time gate's hard bound), so
the operator can press Space early enough in a slot and still TX in that
slot — at the 3s default both the middle and end Costas sync arrays still
air, so receivers keep two sync references.

### `CachedStationLookup` (pancetta / priority_evaluator.rs)

Coordinator-level implementation of `WorkedStationLookup`. Holds in-memory snapshots
of worked stations (per band), recent failures, needed DXCC entities, needed grids,
rarity scores from cqdx.io, notable callsigns, and network SNR data. Refreshed
periodically by the coordinator from cqdx.io and the QSO log.

### `AdifLogWriter` (pancetta-qso)

Writes completed QSO records to `~/.pancetta/qsos.adi` in ADIF format. The file is
append-only and vendor-neutral — it can be imported directly into WSJT-X, N1MM+, LoTW,
eQSL, or any logging application that accepts ADIF. This file is the durable
source of truth; back it up. `AdifLogWriter` takes a lock on the empty sibling file
`qsos.adi.lock` for each write (PAN-214; after 60 s busy it writes anyway rather than
drop a QSO), so live logging and `pancetta import` take turns. `pancetta import` holds
the lock while it appends other loggers' records, verbatim, as one block
(`write_import_block`), and records a receipt in `~/.pancetta/imports/` so
`pancetta import --undo` can remove exactly that block, in place, under the same lock.

### Coordinator QSO persistence (pancetta)

The coordinator's QSO persistence lives in
`pancetta/src/coordinator/qso.rs`. On each completed QSO it writes to both
the ADIF file (via `AdifLogWriter`) and to the sqlx-backed SQLite index
(`~/.pancetta/qso.db`). The index is rebuilt from the ADIF on startup when
missing or stale; it is safe to delete. The legacy sync rusqlite path is
gone; pancetta-qso is async-only via sqlx.

**Migration**: on the first startup after upgrade, if `qso.db` exists but `qsos.adi`
does not, the coordinator auto-exports all rows from the old database into a fresh ADIF
file before opening the new logging path. This runs before either writer opens a
file (PAN-127).

---

## FT8 Protocol Notes

- Slot duration: 15 seconds (TX starts at 0s or 15s boundary)
- Audio passband: ~200–3000 Hz above suppressed carrier
- Modulation: 8-GFSK, 6.25 Hz tone spacing, 12000 samples/sec
- Coding: LDPC (174,87) + 12-bit CRC
- Message types: CQ, directed (call/grid/report/RR73/73), ARRL contest, free-text
- OSD (Ordered Statistics Decoding) extends decode depth beyond standard LDPC

`pancetta-ft8` is bit-exact with ft8_lib and WSJT-X.

---

## Decode Pipeline Stages (Budget-Governed Anytime Decoder)

As of the 2026-07-06 decoder-speed-overhaul (spec
`docs/superpowers/specs/2026-07-06-decoder-speed-overhaul-design.md`), a single
decode window (`Ft8Decoder::decode_window*`) runs as an **anytime algorithm**:
run to completion it produces the same result as before this work; stopped
early under a wall-clock `DecodeBudget`, it still returns everything decoded
so far, in a fixed priority order. Stages, in execution order:

```
sync candidates ranked by sync score
        |
        v
  S1-floor   -- top-ranked candidates; their coarse attempts run
        |       UNCONDITIONALLY (always runs -- this alone matches the
        |       pre-overhaul single-pass decoder's recall floor). The
        |       FFT sweep after a failed coarse attempt is budget-gated
        |       (FT8: PAN-313; FT4: PAN-591). On FT8 the sweep runs
        |       inside S1-floor and the a-priori retries moved to
        |       ap-retry (PAN-592); on FT4 S1-floor is coarse only
        v
  S1-sweep   -- FT4 only (PAN-591): each failed floor candidate's
        |       budgeted FFT sweep,
        |       best-first -- clear of every coarse decode before next
        |       to one, then by sync score -- dispatched in that order
        v
  S2-rest    -- remaining candidates, gated by DecodeBudget.has_time()
        |       (skipped once the budget is exhausted)
        v
  ap-retry   -- FT8 and FT4 (PAN-592, PAN-600): a-priori (AP1/AP2/AP3/AP4) retries
        |       for candidates whose ordinary attempt failed, gated per
        |       candidate, per frequency trial and per BP run. Candidates
        |       within 31.25 Hz of the QSO partner go first. Rows
        |       ("ap-retry", wall ms, decodes, skipped) and
        |       ("ap-retry-work", worker ms, candidates, BP runs). Eco
        |       (1 ms) has no budget left here, so it runs no AP retries.
        |       FT2 keeps the AP retry unbudgeted inside the candidate attempt.
        |       On a busy FT4 slot at Standard, S1-sweep and S2-rest
        |       can spend the budget before ap-retry starts (PAN-600)
        v
  S3         -- BP escalation ladder: candidates that fail LDPC at a
        |       floor iteration count get a continued (not restarted)
        |       BP pass up to a deeper iteration count. Ships
        |       DISABLED (escalation_enabled=false) -- its own A/B
        |       data showed BP iterations are a small fraction of
        |       total decode cost (Costas sync + FFT dominate), so
        |       enabling it wasn't worth it. KNOWN LIMITATION: when
        |       enabled, escalates in candidate sync-score-rank order,
        |       not by a global most-promising-first ranking -- see
        |       CLAUDE.md's decoder-speed-overhaul bullet.
        v
  S4-cross-cycle  -- cross-cycle joint decode, budget-gated
        v
  S5-multipass    -- multi-pass residual re-decode, budget-gated
        v
  S6-joint-pair   -- joint-pair (dual-miss) decode, budget-gated
        v
  S7-a7           -- AP/a7 injection pass, budget-gated
        |
        v
  shared finalize tail (dedup, CRC, message parsing)
```

Each of S2-S7 is checkpointed at its entry: if `DecodeBudget::has_time()` is
false, the stage is skipped (recorded in `DecodeBudgetReport.stages` for
telemetry) rather than run. **Tests and CI use `DecodeBudget::unlimited()`;
the research harness does too unless `--effort`/`--budget-anchor` is passed**
— so default recall measurements stay deterministic and comparable across
runs. `eval --budget-anchor receipt --merge-ft8lib` (PAN-110) instead scores
the shipped pipeline: ft8_lib plus the native decoder, merged by
`pancetta_ft8::merge`, under a deadline anchored at window receipt.

In production, the coordinator publishes a real wall-clock budget together
with the decoder config it was derived with, as one `DecodeWindowConfig` behind
one lock that the FT8 loop reads once per window (PAN-164), from the
operator's **decode-effort preset**
(`[decoder]` config section, or the live `e` TUI key): `Eco` (1ms, floor-only),
`Standard` (250ms), `Deep` (1000ms), `Max` (the protocol ceiling: 2000 ms FT8 / 800 ms FT4, anchored at window receipt), or `Auto` (derived
from the probed hardware tier — see `pancetta/src/coordinator/effort.rs`).
This mapping **subsumes** the older per-hardware-tier `Ft8Config` field
rewrites (`apply_tier` no longer touches `Ft8Config` directly).

---

## Known Gaps

- Grid "needed" set is never populated. cqdx.io has no
  `entities/needed-grids` endpoint yet; `is_needed_grid` returns
  `false` when the local set is empty so the priority weight doesn't
  inflate.
- cqdx.io `GET /api/v1/spots?live=true` response envelope key (`groups`)
  is unverified against the live API. A gated live test exists:
  `CQDX_TOKEN=pat_xxx cargo test -p pancetta-cqdx test_live_spots_envelope -- --ignored --nocapture`.

## Recent Milestones

- **Phase 1** — Loopback QSO. Full CQ-to-73 exchange through the
  encode → modulate → decode pipeline, with state-machine tests.
- **Phase 2** — Autonomous operator + priority engine. Configurable
  weighted scoring, POTA/SOTA detection.
- **Phase 3** — Multi-stream TX. `SmartFrequencyAllocator` selects
  audio frequencies; up to N parallel QSOs in one slot.
- **Phase 4** — Hardware integration (complete, 2026-04-26). hamlib
  CAT control via rigctld short-form commands; first real-rig TX
  validated on a Yaesu FTdx10 with clean ALC and tail-end PSKReporter
  spots across NA + EU.
- **Phase 5** (current) — Full autonomous QSO loop on real hardware:
  CQ → grid → report → RR73 end-to-end without operator intervention.
