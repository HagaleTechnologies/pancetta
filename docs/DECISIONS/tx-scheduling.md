<!-- Covers: TX scheduling. Content moved from CLAUDE.md 2026-07-07.
     For current behavior trust the code and specs in `docs/superpowers/specs/`. -->

# TX scheduling

## One candidate set for both TX-offset resolution paths (PAN-80, 2026-10-24)

`AutonomousOperator::allocate_smart_frequency_in_range` resolves every adaptive
TX-offset relocation (a stall `Switch`, an occupied-target `Revert`, a `u`
nudge) through one of two paths: spectral ranking once a waterfall has landed,
or the no-snapshot fallback before that (a fresh start, an Autonomous-task
restart). Each path used to build and filter its own candidate grid. Twice on
PR #350 a constraint was added to the spectral path only: round 2 bound the
Hound window there while the fallback only clamped its result into the
window, and round 3 bound the `avoid_hz`/`also_avoid_hz` exclusions there
while the fallback ignored them until `allocate_cq_frequency_excluding`
re-implemented them. Round 3 closed the known gap, but nothing stopped a third
constraint kind from repeating it.

The grids themselves also disagreed. The spectral path stepped
`FrequencyAllocatorConfig::step_hz` (25 Hz) over the configured `range`; the
fallback stepped a hardcoded 75 Hz over a hardcoded (200, 2800). A valid
`[hound]` window such as (1130, 1155) holds 1150 on the 25 Hz grid and no point
on the 75 Hz one, so the same `Switch` was honored or refused depending only on
whether a waterfall had landed. A `step_hz` or `range` other than the default
bound only the spectral path.

The resolution now builds one `frequency::TxOffsetConstraints` (window,
`avoid_hz`, `also_avoid_hz`, `min_separation_hz`, with today's inclusive-window
and `>=` separation rules), and both paths take their candidates from
`frequency::admissible_candidates`, the only candidate-grid loop in the
allocation code. It steps `step_hz` from `range.0` over the `sweep_bounds`
widening (PAN-72 round 6) and keeps only what the constraints admit. Then:

- with a snapshot, `SmartFrequencyAllocator::rank_admissible_candidates` scores
  the candidates with the unchanged seven-term score, the CQ-mode live-spot
  boost applies as before, and the best is taken;
- without one, `FrequencyAllocator::clearance_pick` applies the unchanged
  clearance formula (distance to the nearest own QSO minus 20 per observed
  decode within 100 Hz);
- one tail follows both: no candidate returns `avoid_hz` unchanged (the signal
  `apply_tx_offset_switch` refuses as `OffsetActionNoOp`), and with no
  `avoid_hz` the unconstrained `allocate_cq_frequency` pick is clamped into the
  window.

A future constraint kind goes into `TxOffsetConstraints` and binds on both
paths by construction. `allocate_cq_frequency_excluding` and
`rank_candidates_in_range` are deleted; `rank_candidates` and
`rank_candidates_with_parity` (the placement instrument, `sim.rs`) are
unconstrained wrappers over `rank_admissible_candidates`.

- **Spectral picks are unchanged.** Scoring is per candidate, so filtering
  before scoring gives the same scores as filtering after, and the stable sort
  over the ascending grid keeps tie order. The boost re-sorts in place as before.
- **The fallback joins the configured grid.** This is the one intended behavior
  change: narrow windows the 75 Hz grid could not represent are searched,
  `step_hz`/`range` bind on the fallback, and with own QSOs or observed
  decodes the clearance pick can land on a 25 Hz point between two old 75 Hz
  ones. Fresh-start picks do not move: with no own QSO every clearance is
  `f64::MAX`, so the first grid point (200 on both grids) wins.
- **The last resort keeps its own grid.** `allocate_cq_frequency` still scans
  the legacy allocator's (200, 2800) at 75 Hz, now through the generator with
  no constraints, so its picks are identical and the clamp still dominates.
- **Rejected: share only the predicate.** Keeping two grids leaves the
  window-membership divergence above in place.
- **Rejected: unify the scoring too.** The two layers read different evidence
  (own/observed frequencies versus the snapshot and slot-aware decode
  history), and merging them would change what a pick means. The clearance
  saturation with no own QSO is left as it is; changing it is a scoring policy
  change that needs on-air validation.
- **Tests.** `pancetta-qso` `autonomous::tests::pan80_*`: the spectral picks
  pinned across window/avoid/batch/DX/parity/own/live-spot cases, both-path
  exhaustion, the clamped last resort, Hold precedence, the fresh-start floor,
  the narrow-window, `step_hz` and `range` cases on the fallback, and
  `pan80_every_non_exhaustion_pick_satisfies_the_constraints`, which checks
  360 combinations against an independently computed grid and predicate.
  `frequency::tests` covers the predicate edges, the generator's grid,
  widening and filtering, and `ranked_output_is_unchanged_by_the_generator_rewiring`
  compares the new ranking field for field with a frozen copy of the old scan.
  No on-air run: the loopback suite and these unit tests are the evidence.

## DX-parity evidence is scoped to band and slot grid (PAN-146, 2026-10-21)

PAN-141's pre-PTT hold reads the DX's newest fresh sighting in
`CrossTimeState::a7_recent_calls`. Entries were keyed by callsign with no band
or slot grid, so a sighting heard on 20 m, or on the FT8 grid, could hold a call
on 15 m or in FT4 for one cycle (Codex P2 on PR #370, deferred). Each entry now
records `captured_dial_hz` (from `DecodedMessage::captured_dial_hz`, PAN-67;
0 = unknown) and `slot_ns` (the period its `slot_parity` was computed on). The
gate counts only entries on the frame's slot grid and, per `is_band_change`, on
its band, filtering before the newest-entry pick. The band check is skipped
while either dial is 0, so a session without a CAT dial keeps the PAN-141 hold.
The context's `slot_ns` also sets the freshness window, replacing the separate
parameter at all four call sites (Step 4b/4d, single and multi TX).

- **Filter on read, not invalidate on change.** Clearing the table on a switch
  needs a hook at every dial and mode writer and races decode latency; recorded
  context is race-free.
- **Band, not exact dial.** The captured dial is the exact dial at window close
  (`dsp.rs` `cur_dial_hz`, re-read every audio batch, PAN-67), so an entry keeps
  its pre-retune dial and exact-Hz matching would drop same-band evidence after
  any retune, so the gate defers to `is_band_change` instead.
- **`slot_ns`, not `Protocol`.** Parity is a function of the instant and the
  slot period, and `pancetta-qso` has no non-optional `pancetta-ft8` dependency.
- **Table unchanged.** Still one entry per callsign spelling, newest wins. A
  round trip (20 m → 15 m → 20 m inside the window) can lose the 20 m sighting;
  the gate then proceeds, which is the pre-PAN-141 behaviour for that cycle.
- **Tests.** Unit tests in `schedule_tx_tests` pin cross-band, cross-grid,
  intra-band retune, unknown dial, filter order, Step 4d and the bundle mask.
  `dx_parity_context_worker_tests` runs the real TX worker: a 15 m call
  with a fresh 20 m sighting keys, and the same call on 20 m is held.

## The DX-parity gate holds across a clock step (PAN-489, 2026-11-25)

The gate aged each sighting's wall-clock `decoded_at` against
`SystemTime::now()`. After a system clock step every pre-step sighting either
errored out (backward) or looked stale (forward), so the gate reported no
conflict and the worker could key on the parity the DX was using.
`DxParityContext` now carries the gate's one `SlotClock` reading and the
frame's `scheduled_resync_epoch`, and `tx/gate.rs` and `tx/bundle.rs` read no
wall clock (added to the PAN-484 ban).

- **Step rule.** When the reading's latest resync is younger than one
  freshness window (a reading before the step's `observed_at` counts as
  inside) and the frame was scheduled under the reading's resync epoch, the
  gate holds every frame to a resolved partner with `DxParityHold::ClockStepped`,
  before reading the table and before the poisoned-lock fail-open. Pre-step
  sightings cannot be aged without a per-entry epoch, and a forward step can let
  the table evict them, so the hold does not depend on finding the entry. The
  texts say so: `system clock stepped -10.0 s within the DX-parity window, so
  the DX's earlier sightings cannot be aged`. CQ, manual and tune frames have no
  partner and are never held.
- **Sub-resync tolerance.** A sighting dated at most `SLOT_RESYNC_THRESHOLD_MS`
  into the future counts as age zero; one dated further ahead is a pre-step
  sighting already older than the window in real time, and is skipped.
- **The fence keeps frames scheduled before the step.** A frame whose
  scheduled epoch is older runs the normal age rule, and the PAN-483 fence
  drops it before PTT-on with the step's size. One owner per case.
- **Deferred.** A per-entry resync epoch in `A7ExpectedCall` would let a
  post-step sighting end the hold early; it needs a `pancetta-qso` field and an
  `ft8.rs` change. Revisit if on-air use shows the hold costs QSOs.
- **Remaining effects.** During the window the hold applies even when a
  post-step sighting shows the opposite parity. After a backward step of S
  seconds, pre-step sightings can reappear once the window ends with their
  age understated by S. A forward step under 1 s can push a sighting near the
  end of the window past the freshness cutoff.
- **Tests.** `dx_parity_clock_step_tests` pins the step, eviction, sub-resync,
  window-end and older-epoch cases at function level, the Step 4d text and the
  bundle mask, and runs the real worker for a frame scheduled after the step
  (held) and before it (dropped by the fence).

## The TX worker keeps what it takes off its channel (PAN-73 follow-up, 2026-10-17)

During a keyed transmission the worker takes messages off its own
`Ft8Transmitter` channel to look for a supersede. It used to send the ones it
set aside back through the bus: a producer sending at the same time could
land ahead of them (the coalescer then keyed the stale request and dropped
the fresh one), and a full channel dropped them with no error. The same
re-send pattern ran in the supersede callers, `supersede_multi_reenqueue` and
`coalesce_backlog_into`, whose stop message also landed behind later traffic.

The worker now reads a requeue front (`TxRequeue`, owned by the coordinator
so a PAN-119 restart keeps it) before its channel, and everything it puts
back goes on that front (`TxInbox::requeue_front`). Everything on the front
was received before anything still in the channel, so arrival order holds
with no lock against producers, and nothing can be dropped. A supersede
winner goes on the front after the siphoned traffic, so it stays first
(PR #346 round 4). Putting messages back is a synchronous splice, so it adds
no await before a disarm's PTT-off, and nothing on the front runs before the
playback-disarm flush finishes.

Not done: a mutex-guarded intake for all producers (needed only for a
cross-QSO priority scheduler), and checked sends for the re-sends (they
still land behind concurrent producers). External producers still drop on
a full channel (10000), the bus's general contract (review item H-49).

## Post-gate relocation revalidation (PAN-145, 2026-10-16)

A successful QSO offset switch bumps a per-QSO epoch under `ptt_sync_gate`,
before committing the frequency. The TX worker snapshots epochs before its
intent read and compares them after acquiring the gate. An offset switch across
that interval drops the single frame or the whole summed bundle before PTT,
with unaired accounting and pivot-tombstone cleanup. Counters are keyed by raw
QSO ids, shared through coordinator injection, and retained across manager
clones. Unrelated QSOs and frames without a QSO id do not trigger this check.

Only `apply_tx_offset_switch` bumps the counter. Other `QsoManager` paths that
move a QSO's TX offset, for example the drift relatch on a Tx=Rx QSO and the
Hound QSY, take neither the gate nor the counter, as before PAN-143. A newer
request they produce reaches the worker as a `MessageToSend`; if it lands after
the intent read, the old frame keys and the existing supersede handling applies.

A second read of `latest_tx_intent` cannot establish freshness: the coordinator
updates it asynchronously after the relocation publishes its events. Holding
the gate through modulation would add DSP latency without closing that mirror
gap. Rebuilding after the wait would duplicate the same vulnerable read and the
encoding path. The epoch comparison therefore uses PAN-148's drop-only final
gate; a fresh request can key a later eligible slot. The PTT gate still prevents
any later offset switch while the worker is preparing to key. See the PAN-145
amendment in `docs/superpowers/specs/2026-09-12-pan-143-ptt-shared-synchronization-design.md`.

## DX-slot-aware TX scheduling

`pancetta/src/coordinator/tx.rs`: WSJT-X-style. Every `DecodedMessage` carries `slot_parity`; the QSO state machine latches `tx_parity = opposite_of(dx_parity)` at QSO start; the TX scheduler picks the next slot of that parity, padding silent samples if early or skip-ahead-cursoring into the modulated waveform if late (up to `tx_late_max_ms`, default 3s, minus the unconditional coalesce window + safety margin reserved at the queue-time acceptance check). Past that, defers 30s. Never collides with the DX's parity. See `docs/superpowers/specs/2026-04-27-dx-slot-aware-tx-design.md` — its "the first received decode will refine the parity for any subsequent QSO responses" promise is now implemented (2026-07-18 review, Batch 2): a QSO opened with no observed `dx_parity` (a cluster/DX-Hunter spot pick) latches a provisional parity and refines it to the true opposite-of-DX value on the first genuine decode from the latched partner.

## Half-duplex parity scheduler + always-answer-callers (#39)

`pancetta-qso/src/qso_manager.rs`, `pancetta/src/coordinator/qso.rs`: FT8 is deaf while transmitting, so **every concurrent active QSO must transmit on the same parity** — the opposite 15s window stays free to hear responses; we never TX in sequential windows. Pure `admit_new_qso(current_side, desired) -> TxAdmission::{Admit,Queue}` (idle adopts the side, unpinned desire rides the live side, same-side runs concurrent, cross-side queues — never preempts) + `QsoManager::current_tx_side()` (the parity active QSOs are committed to). Gated into the autonomous `StartAutonomousQso` handler: a cross-parity pounce/CQ is deferred this slot (the DX re-CQs and we re-evaluate once the side clears). **Always-answer-callers**: an always-on decode-loop path (`classify_caller_answer` + `maybe_answer_caller`) answers a station calling us **independent of the autonomous toggle** — `classify_caller_answer` maps a frame directed at us to the reply rung (CqResponse→Report, SignalReport→ReportAck, ReportAck→Rr73, FinalConfirmation→73; compound-aware). Gated by TxPolicy != Disabled + no-active-or-recent-QSO-with-them (`has_active_or_recent_qso_with`) + parity-admit + capacity (`max_concurrent_qsos`). Since PAN-120, new caller admission also requires console presence or `unattended_policy = "respond_only"`. Carries no failure-backoff, so it also satisfies #43 part 2 (answer a DX that calls us after our initiation watchdog retired the QSO).

## Direct-caller presence policy (PAN-120)

The three opening paths remain distinct: `start_cq` originates CQ,
`respond_to_cq_with` pounces on another station's CQ, and `respond_to_caller`
answers a decoded call addressed to us. Autonomous CQ and pounce still pass
`allows_initiation() && operator_present`; the new config never enters that
scheduling predicate.

`[autonomous].unattended_policy` is `off` by default. `off` requires presence to
open an automatic direct-call reply; `respond_only` permits that admission
without console activity. This changes the previous default, which admitted new
direct callers without checking presence. The QSO component snapshots the
setting at startup, independently of `autonomous.enabled`, and reads the shared
local-keypress atomic for each attempt under its admission lock. Changes require
a restart; remote heartbeats remain excluded from presence.

Existing-QSO processing runs first and remains outside this new admission gate.
An established exchange, including an answer to an already-open CQ, can advance
as the same QSO after presence expires. Duplicate/recent contacts, parity,
capacity, runtime TX policy and downstream safety checks keep their own gates.
The policy is applied in the decode-loop caller helper, leaving explicit manual
and remote manager calls unchanged. It is distinct from runtime
`TxPolicy::RespondOnly`; `TxPolicy::Disabled` blocks a new caller reply.

Autonomous `policy_dropped` and `presence_dropped` counts still describe only
CQ/pounce openings. Caller admission emits its own structured `tx.policy` event
with the callsign, reply step, setting and outcome counts. Only a successful
`respond_to_caller` result without presence reports `respond_only_admitted=1`,
with the actual QSO id. That records admission, not PTT or delivery. Runtime TX
policy wins attribution when both policy and presence block. The existing
presence-transition diagnostic explains which caller rule is in force; it
remains edge-triggered in the same diagnostics overlay.

The rationale follows the repository's [§97.221(c) analysis](../fcc-part97-compliance.md),
with a narrower product decision than its older pounce recommendation. A decoded
callsign alone does not prove how the other station is controlled. No
frequency-based unattended exception is introduced. See [configuration](../CONFIG.md#autonomous--the-brain).

## Manual multi-transmit + cross-parity queue (#40)

`pancetta/src/coordinator/qso.rs`: the TX coalescer (`coalesce_transmit_requests`) already multi-streams concurrent same-parity QSOs into one `MultiTransmitRequest`, so selecting 2+ DX in the **same window** runs them at once. The manual `StartQso` handler parity-gates each pick: same/idle side starts immediately; a **cross-window** pick is deferred into `PendingManualCalls` (dedup by callsign, bounded 16) with an operator status line, never preempting a live QSO. `promote_pending_manual_calls` drains the queue when a QSO goes terminal — on completion **after the 45s TX grace** (so the trailing 73 and the new opposite-window call never key in sequential slots) and immediately on failure — adopting the freed side (or the oldest queued call's parity when idle) and starting matching calls, oldest first, up to the free capacity (PAN-78; see below); cross-parity ones, and matching ones with no free slot, keep waiting. Pure `partition_pending_calls` split (unit-tested). Operator rule: queue cross-parity, never preempt, flip sides only when the current side's QSOs all finish. As of the 2026-07-18 review's Batch 2, `RespondToCaller` (the manual answer-a-caller path) runs through this same `admit_new_qso` gate too — previously it was the one manual entry point that admitted immediately regardless of the committed side.

Queued-call expiry (PAN-289): each queued call is stamped on both clocks (`QueueStamp`: a monotonic `Instant` and a `UtcTimestamp` (jiff) wall time). Its age is the larger of the two elapsed times, with a negative wall elapsed counted as zero. The wall clock counts time the machine spent asleep, which `Instant` does not (`CLOCK_MONOTONIC` on Linux, `CLOCK_UPTIME_RAW` on macOS), so a call queued just before a sleep cannot fire on wake. The monotonic clock keeps a backward NTP step from extending a call's life; a forward step expires calls early, the safe direction. A call at or past `QUEUED_CALL_TTL` (10 minutes) is retired by the 15 s watchdog and also dropped at the start of every `promote_pending_manual_calls` pass, before the parity partition, so an expired head can neither start nor choose the side an idle station adopts. Both paths report through `report_expired_calls` with the same status line and diagnostic. The snapshot's `waited_secs` uses the same age.

Bundles are **not** allowed to silently disagree on parity or collide in frequency: `coalesce_transmit_requests` and the autonomous plan-bundler both exclude (never coerce) a retained stream whose `tx_parity` disagrees with the bundle's anchor, or whose `frequency_offset` falls within `MIN_TX_SEPARATION_HZ` of an already-retained stream — an excluded stream is not dropped, it transmits individually on its own parity/offset next cycle (Batch 2 for the parity check, Batch 3 for the frequency check). This closes a real gap: a bundle previously assumed its folded streams "naturally" shared one parity, which wasn't actually enforced anywhere.

## Manual admission capacity gate (PAN-78)

`max_concurrent_qsos` used to be enforced only by the TX worker's coalescer (`coalesce_transmit_requests`), which sees only the `TransmitRequest`s drained in one cycle. A QSO that has transmitted and is now waiting for a reply sends nothing, so it was invisible: with the default cap of 1, calling K1AAA and then K2BBB on the same window opened both, and K2BBB transmitted while K1AAA was still active. The cross-parity queue had the same hole: a window flip with N queued calls opened N QSOs at once.

**One rule.** `capacity_snapshot` (`pancetta/src/coordinator/qso.rs`) is the single concurrent-QSO capacity rule for every QSO the QSO component opens. It was extracted unchanged from `maybe_answer_caller`'s step-4 check, which still uses it (byte-identical decisions and diagnostics). Outside Fox mode it compares `QsoManager::active_qso_count()` (non-terminal QSOs) with `max_concurrent_qsos`; in Fox mode it compares `active_caller_qso_count()` with `fox_max_streams`. The decision itself is the pure `pancetta_qso::admit_within_capacity(active, cap)` (admit iff `active < cap`), the sibling of `admit_new_qso`. It deliberately does not count `active_tx_qsos`: that set keeps completed QSOs for the 45 s TX grace, and counting it would add a 45 s penalty to every back-to-back QSO. A completed QSO's trailing 73 alongside the next QSO's first call is still bounded per cycle by the unchanged TX cap.

**Refuse, not queue.** `StartQso`, `RespondToCaller`, `EngageHound` and `StartCq` check capacity after the placeholder, own-callsign and parity gates, immediately before the `QsoManager` open call. At capacity, `refuse_manual_open_at_capacity` refuses the open before any QSO, `MessageToSend` or `TransmitRequest` exists: a status line (`Not calling K2BBB — 1/1 QSOs active (max_concurrent_qsos); finish or abort one first`), a Warn `qso` Diagnostics entry (`Refused call to K2BBB — at capacity 1/1 (max_concurrent_qsos)`), and for a remote request a relayed `TxDenied` (the existing `error` event, `remote TX denied: call to K2BBB refused — at capacity 1/1 (max_concurrent_qsos)`). The relay is gated on `display_feed_enabled` (additive-only) and is not an agent-audit entry: a capacity refusal is not a security denial. Queuing was rejected: queued calls promote only on terminal events, so a refused call could key minutes after the operator moved on. A cross-parity pick still queues exactly as before; capacity is applied when it is promoted.

**Opens that add nothing still pass.** `QsoManager::manual_open_adds_active_qso(callsign, tx_off, step)` reports whether a manual open would add an active QSO or resolve to an existing one: FIX 1 re-call of an active manual QSO, FIX 3 one-for-one supersede of any active QSO with that callsign on that band, FIX B `Rr73` re-key of a manual QSO completed within the 45 s rework grace, and `SeventyThree` (opens at `Completed`, never active). Those opens are never refused, so the gate can never block the "repeated manual actions resolve to the existing QSO" invariant. The `manual_open_predicate_matches_real_open_effect` test pins the predicate to the real open functions. `EngageHound` is a manual `respond_to_cq_with` at the Fox's deterministic low calling offset, so `QsoManager::engage_hound_adds_active_qso` applies the same predicate at that offset: pressing Shift+H again on a Fox already being worked continues that QSO and is never refused. `StartCq` always opens a new QSO and skips the predicate.

**Capacity-aware promotion.** `promote_pending_manual_calls` takes `QsoCapacityLimits` and starts at most `cap - active` (saturating) queued calls per run, oldest first; `partition_pending_calls(queue, side, free_slots)` keeps the rest in order. Parity decides which calls may start; capacity decides how many. Each promoted entry consumes a slot even if it later resolves to an existing QSO: that can delay a queued call by one terminal event but never exceeds the cap. Once the shutdown flag is set, promotion starts no queued call; skipped calls stay queued and end with the process. The completed-TX grace task returns as soon as shutdown begins, without purging or promoting (PAN-274).

**Why `tx.rs` is unchanged.** The coalescer's cap stays the per-cycle stream bound for frames already in flight, including the `admitted.len() == 1` fast path. PR #348's history (an active-count floor that defeated the cap, rounds 4→5; an over-cap re-enqueue livelock, round 6) is why admission is enforced here, against `QsoManager`'s true state, instead of being reconstructed from the TX worker's message-driven view. Admission refuses new QSOs at the true count; it never raises the ceiling for QSOs already admitted.

**Autonomous opens.** The autonomous task still gates on `active_tx_qsos.len()` before it sends `StartAutonomousQso`, but a manual open can fill the slot before that message is handled, so the handler re-checks `capacity_snapshot` (after its parity gate) and skips the open at capacity, rolling back a self-CQ's speculative state like a cross-parity deferral. PAN-76 (merged from main) keeps Fox-admitted Hounds transmitting after Fox mode disengages; its Fox-mode count (active caller QSOs plus Fox-admitted Hounds in their completed grace) lives in `capacity_snapshot`, so manual opens and promotion apply it too. In Fox mode only the Fox's own (Fox-admitted) CQ is a free stream; a CQ started by hand while Fox mode is on counts. Every admission path (the four manual opens, `StartAutonomousQso`, auto-answer, and queued-call promotion in the event forwarder) checks capacity and parity and opens the QSO under one shared admission lock, so two tasks can never both take the last free slot. PAN-75 (rolling back bookkeeping for frames the TX worker drops) is complementary.

### Multi-TX slow-start fix (2026-06-27)

`coordinator/tx.rs`: the worker used to coalesce the instant the FIRST `TransmitRequest` arrived (~10 ms after pickup), committing the slot to a single stream; sibling openings from serial manual keypresses (each crossing two async hops) landed *after* the batch formed and only joined on the next slot via keep-call rearm — so selecting N same-window DX trickled in one-stream-per-cycle instead of all firing in the first window. (Autonomous never showed it: it enqueues all openings as one tight batch between slots.) Fix: a brief **collection window** (`COALESCE_COLLECT_WINDOW_MS = 800`) before the pickup-coalesce, so same-parity openings batch into one `MultiTransmitRequest`. The window is **absorbed by the Step-6 slot-wait** (PTT keys slightly later; audio still emits at the slot boundary), so it adds no real latency in the common single-QSO case; kept short so a request arriving in the final fraction before its slot is rarely pushed a slot. The coalescer (`coalesce_transmit_requests`, already unit-tested) does the actual multi-fold.

## Drop-stale-TX gate (ended-QSO TX purge)

`coordinator/{mod.rs,qso.rs,tx.rs}`: closes the "we keep TXing every cycle after a QSO ended / only a restart fixes it" bug. The coordinator holds `active_tx_qsos: Arc<RwLock<HashSet<String>>>` (uppercased+trimmed qso ids, keyed via `active_tx_qso_key`). The QSO component keeps it in sync from the `QsoEvent` stream: **inserts** on `StateChanged` into any non-terminal active state; **removes immediately** on `StateChanged` into terminal `Failed` (covers Superseded / UserCancelled / Timeout / SignalLost) and on `QsoFailed`; **removes after a 45s grace** (`COMPLETED_TX_GRACE`, spawned delayed task) on `StateChanged` into `Completed` (PAN-280: not on `QsoCompleted`, which now waits for the 73 to air) so the final 73 still goes out but leftover backlog is dropped shortly after. (Was 16s — too short: same-parity TX slots are **30s** apart, so a 73 emitted just too late for the immediate next slot defers a full 30s and the 16s grace expired first, silently dropping it — the operator saw us stop at R-report and had to send 73 by hand, observed on-air with G8KHF 2026-06-23. The coalescer keeps newest-per-QSO so only the single 73 is pending, hence a longer grace can't leak stale report frames.) The grace is per registration (`CompletedTxGrace` in `qso.rs`): each `keep_live` bumps the QSO key's generation, and a purge task removes the key only while its generation is still the newest, so a later registration for the same QSO outlives an earlier purge; a key that reopens from `Completed` (its 73 was not sent) or fails stands its pending purge down (`stand_down`, PAN-280). The auto-73 re-registers the completed QSO it re-keys, so a 73 re-sent past the first grace is not dropped (PAN-275). The TX worker (`tx.rs`, helper `tx_qso_is_live`, fails *open* on a poisoned lock) re-checks at the last instant before keying PTT — after the pre-PTT slot sleep and at defer-time, in **both** the single-`TransmitRequest` and `MultiTransmitRequest` arms (the multi-TX arm's defer-time recheck landed in the 2026-07-18 review's Batch 5, reusing the same per-item `live_mask` partial-liveness rebuild the key-time gate already had) — and drops any item whose `qso_id` is no longer in the set: no PTT, clears the TX strip, sends a failed `TransmitComplete`, logs `target:"tx.policy"` "dropping stale TX for ended QSO …". Requests with `qso_id == None` (manual free-text / tune / test-TX) are never gated. The live-TX indicator is also made unmistakable: bold white-on-red `🔴 TX NOW` chip + frame in `render_tx_strip` for the full ~12.64s the message is keyed, mirrored on the QSO Status panel's "Now:" line (`ui/qso_status.rs::live_tx_for_qso`).

**Multi-TX bundle-arm pivot + tombstone (same-day follow-up, this batch):** Batch 1's Step-4c late pivot (`qso-engine.md`) only covers the single-`TransmitRequest` arm — it swaps ONE in-flight frame's text for a fresher `LatestTxIntent` at key-time. The `MultiTransmitRequest` arm had no equivalent: a bundle's items are encoded once (Step 1) and, until this fix, transmitted verbatim even if one item's QSO advanced (e.g. the DX sent RR73 and the QSO emitted its closing 73) while its frame sat bundled alongside a different, still-in-progress QSO during the pre-PTT wait — observed on-air (SM2LIY re-sent a stale "R-14" report twice after already sending RR73, while bundled with a second manual QSO to C6AVD). New pure fn `pivot_bundle_items` (`coordinator/mod.rs`) is the bundle-arm analogue of `tx_pivot_target`: per item, if `latest_tx_intent` has a differing entry for that `qso_id`, swap `message_text`+`frequency_offset` and report the pivot. `tx.rs`'s multi-TX arm's key-time Step 4b now runs this on the still-live subset right after computing `live_mask` (before the fast-path/rebuild branch) — a pivot alone (even with every item otherwise live) now **forces** the rebuild-via-`encode_and_modulate_multi_tx` path, since the item list holds different text than what Step 1 encoded; the existing partial-staleness rebuild machinery is reused unchanged, just fed the pivoted item list. A new "Step 0-dup (bundle)" gate, mirroring Batch 1's single-TX `is_pivot_duplicate` tombstone check, drops any bundle item that duplicates an already-pivoted-and-sent frame (dropping the whole bundle if every item turns out to be such a duplicate) before Step 0's policy mute.

## TX-frequency hold + adaptive stall escape

`pancetta-qso/src/qso_manager.rs`, `states.rs`, `autonomous.rs`, `pancetta/src/coordinator/{qso.rs,autonomous.rs,tui_relay.rs}`: we hold a QSO's TX audio offset for the whole exchange. The offset is latched once at QSO open into `QsoMetadata.frequency` and reused for every reply/keep-call (the allocator runs only at open); the one mid-QSO mover is the adaptive stall escape (PAN-72, 2026-09-04).

**Detection (`QsoMetadata.stall_cycles`).** The keep-call re-send in `rearm_manual_calls_at` *is* the stall signal — reaching it means the DX did not advance the QSO since the last slot — so that site is the sole incrementer of `stall_cycles`. Since PAN-128 the count is per own-parity TX slot, not per emission: a QSO only keys on its own parity (every OTHER protocol slot), so each rearm records the own-parity TX slot it feeds and only the first emission feeding a slot no surviving attempt holds counts; with `qso_stall_switch_after = N` the switch trips on the emission feeding the N-th distinct own TX slot. This counts **silence** as well as a repeated/non-advancing frame, which the superseded mechanism never did. A repeated report with the same or a corrected value in `SendingReport` sends nothing and leaves `last_call_at`/`call_count` untouched, so the rearm treats it exactly like silence (PAN-129, PAN-498). Before, its restamp held the rearm back a full slot from every decode, so FT8/FT4 detection relied on the 5 s poll fitting the window, and FT2 skipped re-sends and switched late. For a corrected report (PAN-498) under alternating parity, `corrected_report_air_timeline_tests` (PAN-506) gives every decode in a timeline one lag after the DX's slot ends: 0.1 to 1.7 s in 0.2 s steps on FT8, 0.1 to 0.5 s in 0.1 s steps on FT4. There it pins, on the current engine, that every own slot gets an R-report target and that the requests match silence. The targets come from `tx_target_slot`, not the TX worker. A one-off run with the guard reverted kept the same own-slot targets in that sweep and changed only how many repeat requests were queued and when. Outside the sweep the restamp could cost a slot: with the first report decoded 0.1 s and an FT4 correction 3.3 s after the DX's slot ended, some poll phases left one own slot without an R-report target. No test pins the reverted-guard cases. Any genuine forward advance (`process_message_for_qso`) resets it to 0 and latches the current offset into `QsoMetadata.last_known_good_offset_hz`.

**Action (`QsoEvent::TxOffsetActionNeeded`).** Once `stall_cycles >= TimeoutConfig::qso_stall_switch_after` (default 4, operator-facing as `[autonomous] qso_stall_switch_after`) and **only in `TxFreqMode::Auto`**, the manager emits `TxOffsetActionNeeded{qso_id, action}` and resets `stall_cycles` so one stall fires once. The Switch/Revert ping-pong is decided against `last_known_good_offset_hz`: none recorded, or we are currently *on* it → `Switch{avoid_hz: current}`; we are on a previously-switched offset → `Revert{target_hz: last_known_good}`. So a QSO switches away from known-good on the first stall, comes back on the second, switches away again on the third.

**Resolution.** `QsoManager` never calls the allocator (single-scorer invariant). The coordinator's QSO event-forwarder pushes the action onto `pending_qso_offset_requests: Arc<Mutex<Vec<_>>>` — the same mailbox shape as `pending_autonomous_cq_dispatch_failures` — which the Autonomous task drains once per slot: `Switch` resolves through the same `allocate_smart_frequency(avoid_hz)` the CQ-hunting switch uses, `Revert` uses `target_hz` directly. Either way it commits via `QsoManager::apply_tx_offset_switch`, the sole external mutator of an active QSO's offset (clamps to the *active-QSO* band [200, 2900] — deliberately wider than the 300–2700 band the allocator PICKS fresh offsets in, since a `Revert` target may be an unclamped reply offset the QSO demonstrably worked on; updates both `metadata.frequency` and the state's embedded frequency, clears `pending_freq_drift`, resets `stall_cycles`), and mirrors the applied offset into `active_tx_offsets` so the allocator's self-avoidance and the next nudge's `avoid_hz` see where the QSO actually is. This **closes FQ-F10**: routing through the smart allocator makes the move aware of our other active streams (`own_frequencies`) and of the spectrum, which the old blind `+300 Hz` hop was not.

**Manual escape (`u`).** The operator can force the same thing at any time without leaving Auto: `u` pushes a forced `Switch` for the active QSO onto that same mailbox (threshold bypassed), or — with no QSO running — arms `pending_cq_offset_nudge`, a one-shot flag the Autonomous task forwards into `AutonomousOperator::request_manual_switch`. It never touches `tx_freq_mode`/`tx_offset_hold_hz`. In Hold it is a declared no-op with a status line, not a silent one: the allocator's Hold branch ignores `avoid_hz` and returns the parked offset, so queueing a Switch there would either do nothing or drag a held QSO onto the park offset.

**Auto-initiated QSOs never reach the stall switch, by design (PAN-81, closed 2026-11-09).** An autonomously initiated QSO gets the opening send plus one resend (`AUTO_RESEND_MAX_CALLS = 2`) before its 30 s report timeout retires it, so `stall_cycles` peaks at 1 and never meets the default `qso_stall_switch_after = 4`. We keep it that way. For a pounce the station chose itself, dropping a stalled QSO and picking the next station beats moving the offset and chasing; the 30 s / 2-call bound (SM-F6) stays untouched. The escape matters for manual QSOs, where the operator has committed to that station. The mechanism stays written generally, so lowering the threshold or raising the cap would activate it for Auto QSOs without new code.

**Round-1 review hardening (Codex on PR #350, 2026-09-05).** Nine findings, all fixed inline per the convergence policy. Six touch this mechanism directly:

- *Forward progress is role-agnostic.* `dx_frame_advanced` was computed from `ladder_rank`, which is deliberately Caller-shaped so it can be compared against a `ResponseStep` in the manual context-reply path — it ranks neither `CallingCq` nor `WaitingForReport`. A caller answering an unanswered CQ therefore read as "no progress" and the CQ's stall streak carried into the established exchange (three unanswered CQs + one missed report slot = an immediate switch, with no known-good offset recorded). A separate `progress_rank` now covers both roles rung for rung (`CallingCq`/`RespondingToCq` → 0, `WaitingForReport`/`SendingReport` → 1, the confirmation pair → 2, `Completed` → 3) and drives the forward-progress predicate only; `ladder_rank` is untouched.
- *Hound QSY re-anchors known-good.* The QSY into the response region rides the same `RespondingToCq → SendingReport` advance that records known-good, so known-good was pinned to the PRE-QSY low calling offset and a later `SendingReport` stall emitted `Revert` straight back into the calling region — undoing the procedure move. The QSY block now records the post-QSY offset as known-good, keeping switch/revert working *within* the response region for a merely slow Fox.
- *Terminal QSOs refuse offset actions.* Completed entries stay in the map (and in `active_tx_offsets` for the 45s trailing-73 grace window), so a late action still found its QSO; `QsoState::set_frequency` refused terminal states but `metadata.frequency` did not. `apply_tx_offset_switch` now checks `state.is_active()` before mutating anything and returns `QsoManagerError::QsoNotActive`.
- *Staleness token.* The drain runs once per 15s slot, so the DX can advance in between — resetting `stall_cycles` and marking the current offset known-good — while the queued request still moves the QSO off it. `QsoMetadata::advance_generation` is bumped in lockstep with those two fields, carried on `TxOffsetActionNeeded` and on the mailbox's new `OffsetActionRequest` element, and re-checked at commit time (`QsoManagerError::OffsetActionStale`). An operator-forced `u` nudge carries `None` and is never stale. Both this and the terminal refusal answer `true` to `QsoManagerError::is_expected_offset_action_refusal`, so the drain logs them at `debug!`.
- *Hold is re-read at commit time, and batch offsets are reserved.* An action queued under Auto could be committed after the operator pressed `f` (a `Switch` resolves through the allocator's Hold early return onto the *parked* offset; a `Revert` skips the allocator entirely) — the drain now discards the whole batch when the mode reads Hold. And because `set_own_frequencies` only syncs the allocator later in the same tick, every `Switch` in one batch ranked against the identical stale view: two concurrent QSOs could pick the same candidate. The drain accumulates each committed offset and passes it to the new `allocate_smart_frequency_avoiding` as an extra HARD exclusion (same treatment `avoid_hz` got in Codex round 6 on PR #276, for the same reason: the `own_frequencies` soft penalty is not a guarantee).
- *The UI sees the move.* `apply_tx_offset_switch` now emits `QsoEvent::TxOffsetApplied`, and the event-forwarder's new arm calls the extracted `push_active_qso_snapshot` helper (shared with the pre-existing `StateChanged`/`QsoCompleted`/`QsoFailed` sites). An offset move is not a state transition, and a stalled exchange is exactly where no further transition arrives — the banner and TX-placement marker used to keep the pre-switch offset through multiple switch/revert cycles.

The `u` nudge picked up two of its own: the Hold gate is hoisted above the active-QSO branch so a Hold-mode nudge with no active QSO also reports a declared no-op (the outcome is `CqNudgeArmed`, not `CqNudge`, because whether the armed flag produces a move depends on the operator entering its CQ branch on a later cycle — a fact nothing outside the autonomous task can see, and one `decide_at` re-derives per cycle anyway); and `decide_at`'s thin-decode-history early return now restores `manual_switch_requested` instead of discarding it, since `mem::take` had already consumed it and the manual path's streak is normally below threshold, so the nudge was lost forever — in exactly the post-startup/post-band-hop situation where an operator is most likely to press `u`.

**Round-2 review hardening (Codex on PR #350, 2026-09-06).** Five more findings, all fixed inline:

- *Hound switches are region-constrained.* Round 1's known-good re-anchor fixed the `Revert` case, but a post-QSY Hound's `Switch` still resolved through the general 300–2800 Hz allocator and could land below `response_min_hz`, where the Fox is not listening. The drain now derives a hard Hz window from the QSO's live Hound state — the calling region while `!hound_qsyed`, the response region after — and passes it to a new `allocate_smart_frequency_in_range`, which honors it on the ranked path (returning `avoid_hz`, the established "no valid relocation" signal, when the window empties the list) and clamps the range-blind legacy fallback into it. Operator `[hound]` bounds are used; a non-finite or inverted window degrades to no constraint.
- *Revert targets are re-checked for occupancy.* A `Revert` bypasses the allocator, so with `max_concurrent_qsos > 1` nothing noticed another QSO taking the known-good offset after we switched away from it; committing put two of our own streams inside `min_separation_hz` and the TX coalescer then excluded one from the bundle. The drain now tests the target against `active_tx_offsets` (excluding the QSO's own entry) plus the batch reservations and, when taken, falls back to a fresh allocator-resolved switch avoiding both the stalled offset and the occupied target.
- *The drain runs on this slot's inputs.* It sat ahead of `update_spectral`/`update_live_spots`/`feed_decoded_messages`, so every switch ranked against the PRECEDING slot's occupancy and the placement instrument computed later in the tick could disagree with the decision. Moved below them — still above `set_own_frequencies` (so the committed-offset mirror lands in time for the same tick's sync) and above the `auto_config_enabled` gate (so a manual-only operator's `u` still drains).
- *`u` only nudges a live QSO.* `active_tx_qsos` retains a completed QSO for its 45s trailing-73 grace window, so the nudge's blind first-entry pick could name a terminal QSO — or shadow a live concurrent one — and report "Nudging active QSO" for a request the drain then refused with `QsoNotActive`. Selection now filters against the engine's own active-QSO set, read through the same restart-safe `qso_manager_watch` handle the drain uses; a grace-window-only snapshot correctly falls through to the CQ fallback. Selection-time filtering complements, not replaces, round 1's commit-time refusal.
- *Muted cycles are not stalls.* Under `TxPolicy::Disabled` the coordinator's hard mute blocks every frame `rearm_manual_calls_at` re-emits, yet each blocked re-send was counted as a silent on-air cycle — four of them in Auto moved an established QSO off a known-good offset nothing had transmitted on. `QsoManager` now observes the global policy through a shared atomic (`set_tx_policy_source`, mirroring `set_tx_freq_mode_source`, defaulting to a private `Full`), and both the counter and the action emission are gated on `allows_any_tx()`. Accumulated cycles are kept, not reset: they came from real transmissions.

**Round-3 review hardening (Codex on PR #350, 2026-09-06).** Two findings: the hard exclusions (`avoid_hz` + the batch reservations) bound only inside the allocator's ranked spectral branch, leaving the deterministic no-snapshot fallback — every resolution until the first waterfall lands — free to hand two same-batch switches the identical offset (`allocate_cq_frequency_excluding` now enforces the same exclusions and window there); and the allocator's "no valid relocation exists" signal (`avoid_hz` returned unchanged) was committed as a real move, clearing the QSO's accumulated stall evidence and announcing a `TxOffsetApplied` for a relocation that never happened (`apply_tx_offset_switch` now refuses it as `OffsetActionNoOp` — filed as PAN-79).

**Round-4 review hardening (Codex on PR #350, 2026-09-06).** Four findings; three fixed inline, one deliberately left as-is:

- *Other live QSOs are hard exclusions, not a scoring penalty.* Round 1's `reserved_hz` only ever held offsets committed earlier in the SAME drain batch, so the common crowded-spectrum shape — several live QSOs, exactly one of them switching — left the rest out of the exclusion set entirely. Their offsets reached the allocator only as `score_candidate`'s soft `-50` `own_frequencies` penalty ("effectively eliminates", not *does* eliminate), applied against an occupancy view `set_own_frequencies` does not sync until later in the same tick. The drain now folds the whole `active_tx_offsets` view (minus the QSO being resolved) into the same hard `also_avoid_hz` channel, on both the `Switch` path and the `Revert` re-resolution fallback.
- *The Hound region is revalidated at commit time.* Round 2's window was computed from a `get_qso` snapshot taken before the allocator ran and then handed to an awaited commit; the Fox's first report performs the mandatory calling→response QSY, and an operator-forced `u` nudge carries no generation token, so the advance guard could not catch a QSY landing in that window. `hound_switch_range_hz` moved into `pancetta-qso` (one definition for resolve and commit, now with the inverted/non-finite sanitization the allocator already applied), and `apply_tx_offset_switch` re-derives it from the locked `progress` it is about to mutate — refusing an out-of-region offset as `OffsetActionOutsideHoundRegion` rather than committing it. Refusing rather than re-clamping keeps the stall evidence so the detector re-raises against the correct region.
- *The offset a switch vacated stays valid while its reply is in flight.* A relocation is committed AFTER the frame that triggered it has gone out on the old offset — `rearm_manual_calls_at` re-sends and trips the threshold in one pass, the drain commits on its next tick — so whoever answers that frame answers an offset we have already left. An unanswered manual CQ rejected the answer outright (the new offset in `CallingCq`, `partner_freq` deliberately `None` pre-establishment, a 15 Hz gate) and would spawn a duplicate QSO; an established QSO credited `last_known_good_offset_hz` to an offset never transmitted on, poisoning the Revert target. Fixed on the receiving side rather than by resequencing the trigger, because the last pre-switch frame is already in flight when the move commits — delaying the emission or the commit by a cycle only moves the same window. `QsoMetadata::pre_switch_offset` records the vacated offset and when we left it; for two FT8 slots it is a second accepted RX baseline at the same tolerance (on top of, never instead of, the current one) and is the offset a forward advance credits as known-good. Consumed on the first advance after a switch.
- *Deliberately not fixed: `CallInitiation::Auto` QSOs can't reach the stall threshold.* `AUTO_RESEND_MAX_CALLS = 2` caps `stall_cycles` at 1 against a default threshold of 4, so an autonomously-initiated pounce/exchange times out before the adaptive mechanism ever fires — only manually-initiated QSOs benefit today. This is the PAN-72 design as approved (see the design doc's "Explicitly out of scope" section): written generally on purpose, left dormant for Auto QSOs specifically to avoid extending the protected 30s/2-call Auto safety bound (`report_timeout`, `AUTO_RESEND_MAX_CALLS` — guards against a past regression). Confirmed intentional rather than reversed; filed as PAN-81 to revisit with real on-air experience.

**Round-5 review hardening (Codex on PR #350, 2026-09-06).** Two findings, both refining round 4's `pre_switch_offset` mechanism for the relocation it did NOT reason about — an operator-forced `u` nudge, which unlike a stall switch is coupled to no old-offset triggering resend:

- *A deferred frame pivots when only its offset changed.* `tx_pivot_target` — the "freshest `MessageToSend` at key-time" check behind the TX worker's Step 4c and `pivot_bundle_items` — compared only `message_text`, so a frame that advanced by MOVING rather than by re-rendering was invisible to it. A switch relocates the QSO without changing what the frame says, so the next rearm publishes the same text at the new `applied_hz`, and an older request still in the worker's (up to ~30s) pre-PTT wait keyed on the offset the switch existed to leave. Round 4's receive-side grace makes a reply to the stale offset ROUTE; it does not make the transmitted frame fresh. `frequency_offset` now joins `message_text` in the comparison — matching what `is_pivot_duplicate` and `classify_incoming_during_tx` already do (PAN-73 rounds 3 and 6) — guarded by `PIVOT_OFFSET_EPSILON_HZ` (0.5 Hz) so float noise cannot report an unchanged re-send as a pivot and plant a tombstone that swallows the next identical request.
- *Credit the offset the advancing reply actually decoded at.* Round 4's crediting rule checked only the clock, so any advance inside `PRE_SWITCH_OFFSET_GRACE` recorded the VACATED offset as known-good. That is right for a stall switch, whose trigger IS the old-offset resend, but a `u` nudge can land on a QSO about to transmit: the next rearm goes out on the NEW offset and its answer arrives well inside the same 30s window, so round 4 credited an offset that had just demonstrably failed and aimed a later `Revert` back at it. The reply's decode frequency is the evidence: the vacated offset is credited only when `message.frequency` matches that baseline under the same tolerance the relevance gate admitted the frame with (taken from the pre-transition state, so a callsign latched by this very advance can't widen it retroactively); the new offset — or a `partner_freq` split matching neither — credits the current offset instead. Overlapping baselines still resolve to the vacated one (proven history). Grace consumed either way.

**Round-6 review hardening (Codex on PR #350, 2026-09-06).** Four findings — all labelled P2 by the reviewer, all real correctness bugs by substance, so fixed inline under the rounds-6-15 policy rather than ticketed:

- *The DX's first report is forward progress.* `progress_rank` collapsed `SendingReport { their_report: None }` and `{ Some(_) }` into one rung, so the transition that turns our outbound from a plain report into an R-report read as "no progress". A switch queued by the preceding threshold-hitting rearm therefore left `advance_generation` unmoved and passed the commit-time stale-action guard, relocating the QSO at the moment the DX finally answered; below the threshold the partial stall streak carried forward. Split (with the analogous `Contest(ExchangingInfo)` `their_serial` split so the dormant contest wiring can't inherit it). `ladder_rank` deliberately unchanged — the manual regression predicate needs both `SendingReport` shapes equal — and a repeated report (`Some -> Some`) still reads as no progress.
- *Credit the new offset when an operator nudge moved a SPLIT QSO.* Round 5's decode-frequency check is evidence only on a Tx=Rx QSO; on a pre-existing split (Hound, an `o` hold, a de-conflict nudge, a passband clamp) the DX transmits at `partner_freq` regardless of where we key, so its reply cannot discriminate our two offsets. The round-5 correction fell back to crediting the vacated offset unconditionally — right for a stall switch (which only fires because that offset stopped working, and whose triggering resend went out on it), wrong for a `u` nudge (which indicts nothing, and after which our very next frame goes out on the NEW offset). Provenance is now threaded rather than guessed: `OffsetRelocationOrigin` replaces the bare `Option<u32>` staleness token on `OffsetActionRequest` and in `apply_tx_offset_switch`'s signature (the token lives inside the `StallDetected` variant, so "no token" can no longer be conflated with "operator forced"), and `QsoMetadata::pre_switch_offset` becomes a `PreSwitchOffset` carrying `operator_forced`. PAN-132 (round 15) extended this to the split the switch's own established-QSO latch creates: any QSO with a `partner_freq` is credited by provenance, and the decode-frequency check now applies only when `partner_freq` is `None` (a switch on an unanswered `CallingCq`).
- *Search the full configured Hound window.* A `[hound]` response region above 2800 Hz was only ever used to FILTER candidates already generated from the allocator's fixed 200–2800 Hz range, so it emptied both the ranked list and the legacy fallback scan: every post-QSY Hound stall switch or `u` nudge resolved back to `avoid_hz` and was refused as a no-op with the configured region never searched. Both scans now take their bounds from one shared `frequency::sweep_bounds`, which only ever WIDENS the sweep and keeps the grid anchored at the configured floor, so an in-range window ranks exactly as before. Ceiling reconciled while there: `[hound]` validation capped at a round 3000 Hz, admitting a (2900, 3000] region no relocation could reach (`apply_tx_offset_switch` clamps to `ACTIVE_QSO_TX_OFFSET_MAX_HZ` = 2900, then its region guard refuses the clamped value) and that `hound_offset_for`'s QSY would write into `metadata.frequency` unclamped. Now 200–2900, the real transmittable envelope.
- *Score switches against the QSO's own TX parity.* The drain passed `None` for `target_parity`, putting `rank_candidates_with_parity` on its slot-blind path — where a frequency quiet only in the opposite (listening) slot can outrank one genuinely clear in the slot we will actually key in, so adaptive recovery could move a colliding QSO straight into another collision. The `get_qso` snapshot the Hound/revert checks already take carries the latched parity; it now feeds both the ordinary `Switch` and the occupied-target `Revert` fallback. Parity only weights scoring — it never filters — so the search can never fail more often.

**Round-7 review hardening (Codex on PR #350, 2026-09-06).** Six findings — all labelled P2 by the reviewer, all real correctness bugs by substance, so fixed inline under the rounds-6-15 policy. One of them (the decoder recentre) is the failure mode the whole mechanism exists to prevent:

- *Recentre the decoder after relocating an unanswered CQ.* With the QSO filter on (the default) `coordinator::ft8`'s main decode is collapsed to ±60 Hz around the shared `active_qso_freq_hz` hint, which was written in exactly one place — the forwarder's `StateChanged` arm. Round 1's `TxOffsetApplied` arm refreshed only the UI snapshot, so an applied switch left the hint on the abandoned offset while the allocator guarantees the move is at least `min_separation_hz` (75 Hz) away. On an unanswered `CallingCq` that is self-sustaining deafness: `partner_freq` is deliberately `None` there (round 5), so the state frequency IS the hint and the switch just changed it — an answer to our NEW CQ offset fell outside the decode search, no decode meant no `StateChanged`, and nothing ever refreshed the hint again. The arm now recomputes the hint from the POST-switch QSO through the extracted `decoder_hint_freq_for` (`partner_freq` when the DX's RX offset is known, the state frequency otherwise), which is also what keeps an ESTABLISHED QSO pointed at the DX — the switch moves only our TX side. A QSO that went terminal in between yields `None` and the hint is left alone; the terminal arms own that clear.
- *Coalesce a drain batch by QSO.* Two requests for one `qso_id` are ordinary — a double `u` press, or (given the streak fix below) an automatic action re-raised alongside a manual nudge. The loop committed all of them in sequence, each commit overwriting `pre_switch_offset` with the previous commit's destination: an intermediate offset nothing ever transmitted on, losing the record of where an answer to the real pre-drain frame is arriving. `coalesce_offset_requests_by_qso` keeps one request per QSO, an `OperatorForced` nudge outranking a `StallDetected` action in either arrival order (the nudge is deliberate and current by construction; the automatic action re-raises next slot anyway), first-arrival otherwise so the `reserved_hz` chain stays deterministic.
- *Preserve the threshold streak when no relocation exists.* PAN-79 taught `apply_tx_offset_switch` to refuse a no-op relocation precisely so a crowded band would not clear valid stall evidence — but the threshold-tripping path had already zeroed `stall_cycles` at EMISSION time, a slot earlier, so the refusal preserved nothing and recovery was pushed out by another full `qso_stall_switch_after` window even if a slot freed up immediately. The emission-time reset is gone: raising an action is not relocating. Two reset sites remain — a successful commit, and a genuine DX advance — and until one lands the QSO re-raises once per slot (bounded to one retry by the coalescing above).
- *Revalidate Hold immediately before each commit.* Round 1's check runs once, before the request loop, and each iteration then awaits twice (`get_qso`, the commit). A contended QSO lock leaves a real window for the operator's `f` press, after which every remaining request in the batch still committed against the stale reading — a `Switch` through the allocator's Hold early return onto the parked offset, a `Revert` without consulting the allocator at all. Re-read per request now; the batch-level check stays as the cheap early-out.
- *Count stalls only after EVERY TX gate permits the frame.* Round 2 closed the `TxPolicy` hard mute, but a `remote_origin` QSO's frames are additionally armed-TX gated in the TX worker. An arm expiry or explicit remote disarm drops every rearmed frame while `TxPolicy` still reads `Full`, and the detector counted that self-inflicted silence as DX silence. `QsoManager::set_remote_tx_permitted_source` (mirroring `set_tx_policy_source`) shares the predicate, consulted only for QSOs that are actually `remote_origin` and defaulting to "permitted" so nothing else changes. Read-only evidence, never a gate: the fail-CLOSED armed-TX check stays in the TX worker, and since `remote_tx_permitted` denies on a poisoned lock a poisoned arm also stops the counting.
- *Count stalls on the active mode's slot cadence.* The rearm gate hardcoded 15 s — FT8's period alone — while `qso_stall_switch_after` is documented in slots, so under FT4 (7.5 s) a threshold of 4 took ~60 s / 8 real slots and under FT2 (3.2 s) far worse, often letting the ordinary QSO watchdog win first. The gate moved to millisecond resolution so 7.5 s is expressible, and the period comes from the coordinator's **shared** `active_slot_ns` atomic — injected via `QsoManager::set_active_slot_ns_source`, mirroring `set_tx_policy_source`, and defaulting to FT8's 15 s so unwired callers are unchanged. The first cut derived it from the *cloned* `QsoManagerConfig::active_mode` string instead, which was wrong in a way the re-review caught: `QsoManager::start()` runs `timeout_check_loop` on a `clone()` and `Clone` copies `config` by value, while `set_active_mode` (the Shift+M handler) mutates only the coordinator's own binding — so a runtime switch into FT4/FT2 never retuned the cadence at all, and a switch FT4 → FT8 left the loop on 7.5 s for what was by then a genuine FT8 QSO, breaking the byte-identity invariant in that sequence. Reading `active_slot_ns` (which `try_switch_operating_mode` rewrites on every switch, from `Protocol::slot_ns()`) also removes the duplicated 15_000 / 7_500 / 3_200 lookup table: one source of slot truth, already correct for a build without the `ft2` feature, tracked live in both directions.

**Round-10 review hardening (Codex on PR #350; the PAN-79 item-2 follow-up).** Round 2 closed the `TxPolicy` hard mute, but the TX worker's own pre-PTT Hamlib hard mute (`tx_hard_mute_reason`) also keeps every rearmed frame off the air, and none of it was visible to `QsoManager`: a supervisor-restart window (PAN-5, designed to span multiple slots), the command loop not yet ready, an undelivered pending frequency/split command, an in-flight rig command, and (since PAN-115) a lost rig CAT link or dead audio output. A Hamlib supervisor restart could therefore accumulate 2+ bogus stall cycles on an established QSO and move it off a known-good offset, the outcome round 2's fix existed to prevent, through a narrower trigger. `QsoManager::set_hamlib_hard_muted_source` now shares the predicate. It is read-only evidence, consulted in `rearm_manual_calls_at`'s `frame_reaches_the_air` check and never a TX gate: the fail-CLOSED pre-PTT check stays in the TX worker. `start_qso_component` wires it from the same atomics that gate reads, and it defaults to "not muted" so unwired callers are unchanged. PAN-79 item 1 (the no-op relocation) is round 3's `OffsetActionNoOp` refusal above; item 2 is this entry. The fix landed inside PR #350 under a `(PAN-72)` trailer, so this entry records its PAN-79 attribution. `a_hamlib_restart_window_accumulates_no_stall_cycles_or_offset_actions` (`coordinator/qso.rs`) pins the join end to end: a real `tx_restart_inhibit` window on the watch-published manager counts no stall cycles and raises no offset action, and counting resumes when the window clears.

**PAN-140 (2026-09-12): first live on-air exercise found a real in-flight-PTT race.** Working W6M, a stall-switch committed 2.8s into an already-in-flight 12.64s transmission — `rearm_manual_calls_at`'s `stall_cycles` increment/threshold check has no guard against a PTT already keyed for the current slot, so the supersede path aborted the audio and re-keyed at the new frequency 2.8s late into the slot, garbling both frames (and with zero operator-visible log trace either way). Fixed in two commits (PR #369): a top-of-loop pre-check + re-queue in `drain_pending_qso_offset_requests`, then — after Codex's single review round caught that the pre-check's own `.await` for `apply_tx_offset_switch`'s write lock reopens the identical window — a real `ptt_active: Arc<AtomicBool>` (`QsoManager::set_ptt_active_source`, mirroring `set_tx_freq_mode_source`) re-checked INSIDE that write lock, immediately before the existing Hold recheck. New `OffsetActionPttInFlight` error, re-queued (not discarded, unlike Hold). Two sibling findings from the same live session, tracked separately: PAN-141 (a manually-latched TX parity can go stale before key-up against a fast-cycling pileup DX that changes callers — and therefore parity — in the gap) and PAN-142 (no operator-visible indicator during the two-strike frequency-drift confirm window, `maybe_confirm_frequency_drift_at`).

**PAN-83 (2026-10-24): credit the frame a reply answered.** Round 6/PAN-132's provenance rule answers "why did we move", not "which of our transmitted frames did this reply answer" — the question that actually decides a split-QSO known-good credit inside a relocation's grace window. The TX worker already reports every frame that aired and the offset it aired on (`TxFrameSent` → `QsoManager::confirm_stall_trigger_aired`); that report is now recorded per QSO (`KeepCallLedger::last_aired`, arrival order = airing order), and the crediting block credits the offset of the frame that aired in the own-parity slot just before the reply's slot (`answered_frame_offset_hz`, anchored on the decode's observed slot parity and the live `active_slot_ns`). Provenance (`PreSwitchOffset::operator_forced`) remains the fallback when no aired frame, no parity, or no in-window record pins the answer down. Anchoring credits to the first offset of a relocation chain was considered and rejected: in the chained case (a nudge followed by a PAN-182-held stall relocation), the second relocation's trigger frame aired on the new offset before the reply, so the reply answers that frame, not the chain's origin — frame provenance handles chains of any length without looking at the chain at all. The Tx=Rx (`partner_freq.is_none()`, i.e. a relocation on an unanswered `CallingCq`) decode-frequency rule and its `partner_freq` latch are unchanged: a station answering our CQ transmits where it clicked us, so its decode frequency already names the frame it answered. Known residual: on a split, a decode processed a full slot or more after its own slot ended anchors the window on a later slot of the reply's parity, so the window admits a later frame of ours instead of the one the reply answered. When that later frame has aired and is the newest on record, its offset is credited with evidence `aired frame`. If the relocation committed before that frame keyed, that is the new offset, which the reply never answered; after a stall switch, provenance would have credited the vacated offset instead. When the newest aired frame falls outside that shifted window, or there is no aired record or no decoded parity, provenance decides as above. The case needs the relocation's two-slot grace to still be live when the decode is processed, so only a relocation committed during or after the reply's own slot reaches it. It is documented, not handled: such a decode belongs to a slot the QSO has already moved past. On-air validation — the deliberate `u`-nudge drill on a live QSO with a pre-existing split, reading the new `Adaptive TX-offset credit: … (evidence: aired frame)` line on `tx.freq` — is still outstanding.

Separately, the autonomous collision-listen jitter (`process_collision_listen`) **holds while a QSO is active** (`active_qso_count>0`) — it only ever seeded the next CQ/opening offset, and only fires from a collision-LISTEN slot (a slot we listened on without transmitting), the "new information" precondition for changing TX frequency.

*Superseded:* the original escape was repeat-only — `QsoMetadata.{last_rx_text,dx_repeat_count}` counting consecutive *identical* non-advancing DX frames, hopping once via `stuck_hopped_offset` (+300 Hz, wrapping in [300,2700]) after `DX_STUCK_REPEAT_THRESHOLD` (4), with a *different* non-advancing frame resetting the streak to 1. Total silence — the common case — was never counted, and the hop was spectrally blind. All of those symbols are removed; one mechanism now, not two.

**Hold-mode now reflects the live parked offset** (2026-07-18 review, Batch 5): `AutonomousOperator::allocate_smart_frequency`'s Hold branch used to return only the static `config.tx_offset_hz`, ignoring the operator's actual `o`-modal parked offset. It now prefers the live `tx_offset_hold_hz` atomic (shared from the coordinator, same one the manual path already reads) when non-zero, falling back to the config value exactly as before when nothing is parked.

## Operator TX-offset control + multi-TX de-confliction

`pancetta-qso/src/qso_manager.rs`, `pancetta/src/coordinator/{qso.rs,tui_relay.rs}`, `pancetta-tui/src/{tui_runner.rs,app.rs,ui/mod.rs}`: on a **manual** call/answer (`StartQso`/`RespondToCaller`), our TX audio offset is chosen by priority **held-offset → de-conflict → Tx=Rx (fallback)**, decoupled from the DX's RX freq via the Hound `partner_freq` mechanism. (Operator note 2026-06-28: Tx=Rx is NOT the natural mode — like WSJT-X "Hold Tx Freq", they place their own offset; Tx=Rx is just the no-opinion fallback.) The pure `compute_manual_tx_offset(dx_freq, hold_mode, held_hz, active_offsets) -> (tx_off, Option<partner_freq>)` in `coordinator/qso.rs`: `candidate = (Hold && held!=0) ? held : dx_freq`, then `deconflict_offset(candidate, active_tx_offsets, MIN_TX_SEPARATION_HZ=75, 300, 2700)` (deterministic outward 25 Hz search, no RNG), then `partner = (tx_off != dx_freq).then_some(dx_freq)`. `respond_to_cq_with`/`respond_to_caller` gained a `partner_freq: Option<f64>` param (all other callers pass `None`; `engage_hound` passes `Some(fox_freq)`); `QsoManager::active_tx_offsets()` lists live streams to de-conflict against. **Regression invariant:** Auto + no held offset + no collision ⇒ `tx_off=dx_freq`, `partner_freq=None` ⇒ byte-identical Tx=Rx (guarded by unit + coord_sim tests). Operator sets the held offset with the **`o`** modal (200–2900 Hz; blank=clear→Auto; setting implies `TxFreqMode::Hold`) → `TuiCommand::SetTxOffset` → relay writes `tx_offset_hold_hz: Arc<AtomicU64>` (0=unset) + `tx_freq_mode`; a title-bar "TX off: NNNN (HOLD)" chip shows when held. The completed-QSO RF stamp uses `metadata.frequency` (our real TX offset), correct under Tx≠Rx. Scope: manual path only (autonomous allocator/pounce + Hound unchanged). Spec: `docs/superpowers/specs/2026-06-28-tx-offset-control-design.md`; plan: `docs/superpowers/plans/2026-06-28-tx-offset-control.md`.

## TX-failure operator visibility (2026-07-12)

`pancetta/src/coordinator/tx.rs`: every genuine TX-attempt failure (invalid frequency, encode/modulate error, defensive cursor-exceeded-waveform cases, multi-TX per-item encode error, whole-bundle multi-TX modulation error) used to only `warn!()` to the log file and send a `MessageType::TransmitComplete { success: false, .. }` consumed by Autonomous for self-CQ correlation (PAN-38), with failed QSO-keyed outcomes now mirrored to the QSO engine (PAN-75). From the operator's view a QSO that can never transmit looked identical to a QSO where the DX just isn't answering — it sat until the manual watchdog (5 min / 25 calls) or the autonomous per-state timeout fired, and the operator had to notice the coincidence and check the log file to learn TX never happened at all. New helper `emit_tx_failure_diagnostic` sends a `Warn`-level `DiagnosticEvent` (target `"tx.encode"`) alongside the existing log line + `TransmitComplete`, so `TX failed: <reason>` shows immediately in the TUI's Diagnostics overlay (Shift+D). Wired into 6 sites across the single-TX and multi-TX paths — including a strictly worse pre-existing gap found in the multi-TX per-item encode loop, where a failed item was silently dropped from `item_texts`/`symbol_sets` with **no** `TransmitComplete` ever sent for it (not even a delayed one). Deliberate policy/security skips (`TxPolicy::Disabled`, stale-QSO-at-defer-time drops, poisoned-arm-lock fail-closed) are deliberately NOT routed through this helper — those are intentional, already have their own operator-visible signal (TX-policy status / the emergency-stop toggle), and aren't the "invisible failure" gap this closes; see the helper's doc comment for the exact boundary. Does not touch QSO-state-machine timeout duration — shortening the wait before declaring a QSO dead (the memory's second, riskier idea) is a separate, deferred design question. Tests: `coordinator::tx::tx_failure_diagnostic_tests` (`tx.rs`).

## QSO/TX deep-review remediation (2026-07-18) — 5 batches, all landed

Full findings + rationale: `docs/qso-tx-deep-review-2026-07-18.md`. Scheduling/allocator-relevant fixes not already called out above, in landing order:

- **Batch 3** (frequency allocator correctness): the spectral snapshot fed to `SmartFrequencyAllocator` was mislabeled `freq_min_hz: 200.0` while the real waterfall bins start at 0 Hz, so every score read spectral data from the wrong bin by ~100-200 Hz — fixed to `0.0`. Decode-history occupancy was stamped with the wall clock at feed time instead of each message's own decoded `slot_parity`, inverting per-slot occupancy near a tick boundary — fixed to use the message's own parity. The "partially clear" scoring term used `15.0_f64.max(25.0 - activity*5.0)`, which clamps UP so a heavily-busy bin scored the same as a lightly-busy one — fixed to floor at 0. `register_qso_frequency`/`release_qso_frequency` were only ever called from unit tests, so the own-frequency-separation criterion could never fire in production — a new coordinator-level `active_tx_offsets` snapshot (mirroring `active_tx_qsos`'s own insert/remove points) is now synced into the allocator every autonomous tick via a bulk-replace `set_own_frequencies`. The autonomous pounce path and the always-on `maybe_answer_caller` path both latched a raw Tx=Rx candidate with no de-confliction against other active streams — both now run through the same `compute_manual_tx_offset`/`deconflict_offset` the manual path already used (a no-op when nothing collides).
- **Batch 5** (`6927e02c`/`41a8d8da`): frequency scoring gained parity-awareness — `rank_candidates_with_parity` weights clearness in the slot we'd actually transmit in far more heavily than the DX's own (irrelevant) listening window, wired end-to-end from the pounce path's known DX parity (`target_parity: None` degrades byte-identically for the self-CQ path, which can't commit to one slot at scoring time). The previously-dead `TuiCommand::FindClearOffset` (`t` key) now actually commits a real held offset via the same path the `o` modal uses, preferring the authoritative placement snapshot.

## Symptom C — adaptive coalesce window + timing-accuracy fix (2026-07-21)

`coordinator/tx.rs`: closes the residual gap left by the 2026-06-27 fix above (see "Multi-TX
slow-start fix" section) — the fixed `COALESCE_COLLECT_WINDOW_MS` (800ms) window still couldn't
batch serial manual keypresses realistically spaced 1-3s apart, so a pileup's siblings still
trickled in one-per-cycle via keep-call rearm instead of joining the first window. Confirmed still
open as of the 2026-07-18 deep review. Fix: the collection window now takes the same 800ms base
wait once, unconditionally (byte-identical to before for the common lone-request case), then
extends in further base-length increments only while the channel's queued-message count keeps
growing, capped by remaining `tx_late_max_ms` headroom (so a request already late in its slot
extends little or not at all) and a protocol-scaled ceiling (`COALESCE_MAX_EXTENSION_MS = 3000`ms
FT8-baseline, scaled like `coalesce_collect_window_ms`). Does not modify
`coalesce_backlog_into`/`coalesce_transmit_requests` — only how long the worker waits before that
existing drain runs once.

**Folded-in timing-accuracy fix:** tracing what happens downstream of `schedule_tx` found that its
`cursor_offset_samples`/`silent_pad_samples` (computed once, at Step 2, from the frozen
`request_received_at`) implicitly assumed audio ships immediately relative to that timestamp — but
for the common current-slot case, `target_slot` is already in the past, so the Step-6 slot-wait is a
no-op and audio actually ships whenever the worker reaches Step 7, i.e. `request_received_at` plus
however long the collection window, encoding, and gate checks actually took. That gap was small
(~800ms) and already-tolerated in production before this fix, but the wider adaptive window would
have grown it proportionally. Fix: `schedule_tx`'s pad/cursor math was split into a standalone
`pad_and_cursor_for_target(now, target_slot, sample_rate)` helper; both TX-worker arms now refresh
just the pad/cursor (never `target_slot`/`deferred` — that decision is made exactly once, per
Symptom B's existing protection) against a freshly-read clock immediately before PTT (Step 5),
using the already-decided `target_slot`. The single-TX arm's existing late-pivot logic (Step 4c)
needed no changes — it already reused `schedule`'s pad/cursor fields, so refreshing them in place
was sufficient. The multi-TX arm's fast-path/rebuild branching (from the double-73/SM2LIY-C6AVD
incident fix, PR #167) is unchanged in its own logic — only where the final audio trim happens
moved, from inside that branching to a single point right before Step 5.

Spec: `docs/superpowers/specs/2026-07-21-symptom-c-adaptive-coalesce-window-design.md`. Plan:
`docs/superpowers/plans/2026-07-21-symptom-c-adaptive-coalesce-window.md`.

## Autonomous runtime-arm gate no longer auto-arms on an interactive launch (2026-07-29)

`autonomous_enabled_runtime` (`hb-161` Phase 5 emergency-stop gate, `coordinator/mod.rs`) is the
atomic flag the autonomous decision loop checks before dispatching any `TransmitRequest`; Shift+Q
clears it, `a` in the TUI toggles it. Previously `start_autonomous_component` (`coordinator/autonomous.rs`)
seeded this gate directly from `config.autonomous.enabled` regardless of how pancetta was launched —
so an interactive TUI session with `autonomous.enabled = true` in config started already
transmitting autonomously, with no `a` keypress needed. Operator-reported (2026-07-29) as not
desirable: an interactive launch should always require an explicit arm.

Fixed by conditioning the seed on `--headless`: `seed_armed = auto_config_enabled && self.headless`.
An interactive (TUI) launch now always starts with the gate closed, requiring `a` to arm, regardless
of config — mirroring Shift+Q's disarm posture. A `--headless` launch is unaffected and still
auto-arms straight from config, since `docs/RUNBOOK.md` documents config as the *only* switch for a
supervised headless station (there is no TUI to press `a` in as an alternative — no other mechanism
exists to flip this gate at runtime). Tests:
`coordinator::autonomous::fq_f9_placement_feed_when_disabled_tests::interactive_launch_never_auto_arms_even_when_config_enabled`
and its `headless_launch_still_auto_arms_from_config_per_runbook` control.

## Hamlib restart windows hard-mute TX without changing operator policy (PAN-5), 2026-07-31

Hamlib supervisor teardown raises `tx_restart_inhibit`, a reference-counted hard-mute separate from
`TxPolicy`, before releasing PTT and tearing down rig-control resources. The inhibit spans teardown,
restart backoff, and the restart attempt, and clears by RAII on success, failure, budget exhaustion,
or unwind. Single-TX, multi-TX, supersede re-key, and manual TUI PTT paths re-check the combined hard
mute at key time; PTT-OFF remains unconditionally allowed.

The counter is deliberately not encoded in `TxPolicy`: policy records operator intent, while the
restart inhibit is transient supervisor-owned safety state. Keeping them separate preserves the
operator's `Disabled`, `RespondOnly`, or `Full` selection across both successful and failed restarts,
and permits nested safety holds without one clearer accidentally unmuting another.

## Rig CAT loss and dead audio output hard-mute TX (PAN-115), 2026-10-11

`tx_hard_mute_reason` takes two more inputs: `rig_conn_state` and a coordinator-owned
`audio_output_alive` flag. TX is refused with `rig is disconnected` while the rig state is
`PollingFailed` (10 failed 500 ms polls, the point where the RIG badge already flips), and with
`audio output device is dead` while the audio output is not calling back. Both follow PAN-5: they are
health-owned safety state ANDed into the single hard mute, never written into `TxPolicy`, so the
operator's own policy survives every loss and recovery, and both clear on their own.

Priority: restart inhibit, then loop-not-ready, then rig disconnected, then audio dead, then pending
CAT state, in-flight CAT command, and `Disabled`. A supervised Hamlib restart therefore still reads
`rig control is restarting`. Hardware faults outrank CAT bookkeeping because they explain more.

Only `PollingFailed` mutes on the rig link. `NotConnected` also means mock rig, rig control disabled,
and not tried yet, so muting on it would break mock-rig and `--no-audio --test-tx` sessions. A real rig
whose first connect fails still reaches `PollingFailed` after 5 s, because the poll task runs
regardless.

**Amended by PAN-617 (2026-12-31): rig control off mutes TX with the `RigControlOff` cause.** The
original record here also said "Rejected: a new `rig_enabled` atomic", on the reasoning that rig-off
keys nothing. That reasoning missed audio-keyed interfaces: with `[rig.interface] enabled = false` the
Hamlib component runs a `MockRig` that accepts every key-down, so the TX worker still modulated the
frame and wrote it to the output device, and a VOX or SignaLink-class interface (or a rig with DATA
VOX) transmitted from the documented "safe to run anywhere" mode. That rejection is superseded. The gate
now takes a fail-closed flag, `rig_control_off::RigControlOffMute`, carried on the `MessageBus` and
checked right after audio-dead and before the CAT bookkeeping, reading `rig control is off`. It starts
muted and is configured by `rig_control_off_mutes(interface_enabled, mock_requested, test_tx)` at
coordinator construction and at every Hamlib (re)start. A dedicated flag is needed because the Hamlib
start folds plain rig-off and `PANCETTA_MOCK_RIG` into one `rig_enabled = false`, and the two must
behave differently. Owner decision (2026-12-30, "Yes, mute it."): plain rig-off mutes, while
`PANCETTA_MOCK_RIG=1` (also accepts `true`, case-insensitively) and `--test-tx` stay TX-capable as
explicit developer opt-ins. Test fixtures that need mock-rig TX set the test-only seam
`RigControlOffMute::test_mock_rig_tx`. `NotConnected` itself still does not mute. When the rig-off
mute is active, the TUI relay shows a rig-off status message for `c`, Space when it dispatches
`CallStation`, and F4.
The readiness strip includes a `◌ RIG CONTROL OFF` notice and reads `■ RX ONLY` when no higher-priority
fault applies. `pancetta doctor` explains the decode-only mute and names both developer opt-ins.
`--no-audio`, `--wav` and `--replay` get no exemption. They have no real output device, and exempting
them would also exempt every test fixture. VOX as a supported keying method is a separate ticket (PAN-618).

**Amended by PAN-618 (2026-12-31): an explicit `rig.ptt.method = "vox"` is the third opt-in.** The
rig-off mute is now derived from the resolved PTT route as well: when `ptt_line::ptt_route` returns
`PttRoute::AudioOnly`, construction and every Hamlib start configure the mute open, so an operator who
chose VOX transmits with CAT off. `--replay` stays muted even with the method set. A CAT-off station
with any other method, including the default `none`, still mutes. The other gates (CAT health while CAT
is enabled, audio health, TX policy, the band plan and remote authority) are unchanged. With CAT off
the operator enters the dial with Shift+F; the mock rig publishes it, so the band-plan gate (I19) checks
the hand-entered dial plus the audio offset. `pancetta doctor` passes the rig row for a CAT-off VOX
profile with `keys on audio (VOX); dial set by hand` and no rigctld probe.

The Hamlib poll loop now redials rigctld while the client reports Disconnected (2 s, doubling to a
30 s cap). This is required, not a convenience. `RigctldClient::get_status()` only reads a cached
flag, and before PAN-115 the only thing that redialled a dropped socket was the TX worker's own
`SetPtt`. With PTT refused, nothing would ever reconnect and TX would stay muted for good. Rejected:
a `rig_conn_state` check in the Hamlib `SetPtt` consumer, which would block that same redial during a
race; upstream gates already cover it.

Audio liveness comes from the cpal output callback, which does one relaxed `fetch_add` per run (no
clock read or lock on the RT thread). An `OutputWatchdog` on the audio thread turns the count into
alive/dead: dead immediately on a stream error, after 2 s without a callback (the RX watchdog's
budget), and alive again only on observed progress after a reopen. The flag fails closed: it is stored
`false` before the audio thread starts and a Drop guard stores `false` on any thread exit. No-device
modes (`--no-audio`, stub, replay) have no output to judge and keep the flag `true`. Rejected:
reusing the RX-input `health_audio_alive` flag, which says nothing about the output device.

Single TX and bundles also re-run the gate synchronously just before Step 4d-arm, closing the window
between the post-wait gate and `SetPtt` for faults that land in it. No mid-transmission abort: a fault
that starts while PTT is already keyed is still ended by the existing PTT watchdog.

The stall detector sees both causes too. The round-10 `hamlib_hard_muted` wiring (see "TX-frequency
hold + adaptive stall escape") reads them, so a dead link or audio device stops the stall clock
instead of tripping a spurious offset switch.

## Out-of-band TX is hard-refused by the band-plan gate (PAN-118), 2026-10-14

The configured band plan (`[rig.frequency.band_plan]`) was display-only: it fed exactly one consumer,
the TUI's manual frequency-entry warning modal. The coordinator's TX gate never consulted it, so a
transmission whose absolute RF fell inside no amateur allocation (reproduced with the dial parked at
15.000 MHz — between 20 m and 17 m) still keyed `SetPtt{true}`. PAN-118 reverses the 2026-07-25
band-plan design's explicit non-goal ("no hard TX block — stays a soft, once-per-session warning"):
the plan is now load-bearing for TX safety.

**Sibling gate, not a ninth parameter.** Every input to `tx_hard_mute_reason` is global,
frequency-independent state ("may the station key at all"); band-plan compliance is per-request —
two bundle items at different audio offsets can straddle an edge at the same instant. Folding it in
would force the one frequency-less consumer (the QSO stall-evidence closure, `qso.rs`) to grow a
parameter it cannot have. Instead `tx_band_plan_mute_reason(tx_rf_hz, &band_plan)` is evaluated
ALONGSIDE the shared gate at every PTT-on decision point: single-TX Step 0 / post-wait /
last-instant, bundle Step 0 / Step 4b key-time / post-wait / final, TuneRequest (admission and
last-instant), and manual PTT
(`ptt_band_plan_refusal`, a sibling of `ptt_on_refusal`). The boolean core stays the single
`pancetta_tui::app::tx_rf_out_of_band_plan` implementation (region tables + `custom_bands`
override) shared with the TUI modal; the dial-vs-split resolution stays the single
`effective_tx_dial`, wrapped by `tx_rf_for_gate` (effective dial + absolute audio offset).

**Dial-0 sentinel skips the check.** An effective TX dial of 0 (`effective_tx_dial` resolved first, so a known split dial with the RX dial still 0 IS gated — PR #446 Codex review) — i.e. `operating_frequency_hz == 0` with no split — is the codebase's "frequency not
yet known" state (mock rig, rig-disabled dev modes, `--replay` seed); refusing there would
permanently block TX in exactly the modes where PTT reaches no radio (PAN-617: that premise did not
consider audio-keyed interfaces, which is why plain rig-off now mutes TX entirely through the
`RigControlOff` cause; the dial-0 skip itself is unchanged), and churn every worker-gate
test that legitimately never sets a dial. Production rig paths seed a real dial at startup (the
Hamlib poll loop's initial `get_frequency`, which startup blocks on), and PAN-115 already refuses
while the CAT link is `PollingFailed`, so the skip's fail-open window has no RF behind it. Rejected:
fail-closed on 0.

**`edge_warnings` is the single master switch** for warn + enforce — no new config fields, no `enforce`
flag. Before PAN-118 the field only suppressed the TUI modal; `edge_warnings = false` now also
disables the hard refusal, so no working config stops working (the documented escape hatch for a
station deliberately parked outside the FT8 tables). Config still loads once at startup; the worker
snapshots `BandPlanConfig` at start, which keeps the last-instant re-check synchronous (atomics + a
local struct; "nothing else runs between this call and the key" still holds).

**Per-item bundle semantics, with a physics boundary.** At bundle Step 0 (items still separate) and
the Step 4b key-time mask (where the existing partial-liveness machinery re-encodes the surviving
subset), an out-of-privilege item is dropped and reported while in-privilege siblings still key —
mirroring `bundle_live_mask`. At the two post-sum sites (post-wait re-key and final pre-PTT), the
waveform is one summed buffer: an out-of-privilege item's audio energy cannot be individually
extracted, so ANY out-of-privilege item holds the whole bundle (nothing keys; every item reported
unaired) — the same whole-bundle hold the existing final liveness check applies to a stale item.

**Bound: the gate reads the dial atomics, not confirmed RF.** `tx_rf_for_gate` reads the shared
`operating_frequency_hz` / `split_tx_frequency_hz` atomics, which can disagree with the rig around a
commanded QSY in both directions. The TUI relay's `SetFrequency` / `SetSplit` handlers and the
autonomous band hop store the requested value before enqueuing the CAT command, and the Hamlib poll
loop stores the rig's current reading every tick, so it can revert a requested value while that
command still sits in the queue. A key-time check in either window gates on a frequency the rig is
not keyed on: FIFO order applies the queued command before the later `SetPtt`, and the
pending/in-flight mute covers a command only once the Hamlib loop is applying it (or while it waits
in a restart pending slot). PAN-209 subsequently moved split recording after confirmed channel
acceptance; its accepted enqueue/store windows are documented in `remote-operation.md`.
PAN-206 closes the rig-side split readback gap: every successful 500 ms Connected poll tick reads
split with rigctld `s` and, when enabled, the TX frequency with `i`. It reconciles
`split_tx_frequency_hz` and echoes `SplitStatus` to the existing TUI chip and remote display feed.
`start_hamlib_component` (boot, supervisor restart, live rig-config reconnect) also runs one
reconciliation after a successful startup connect and before it publishes command-loop readiness.
When that read succeeds, a split already set at the radio is in the gate before the first poll
tick. A failed startup connect, an unobservable or skipped read, and the poll loop's own redial
leave the split to the next successful poll tick.
The poll skips commands in flight and discards a read if the shared split changed during it.
PAN-206 also gives `forward_split_change` a shared observation guard that lives through enqueue,
recording, CAT application, and pending retries. The message carries a cloned owner, so polling
cannot erase an accepted command while it is still queued. A revision invalidates reads that
span a completed command, including repeated commands for the same frequency. Only split-command
creation and poll publication take this short lock; PTT enqueue stays lock-free.
Unsupported split readback is best-effort and does not count toward CAT `PollingFailed`: a read
that fails while the link stays Connected preserves the previous split and logs once per
unavailable episode, re-arming after recovery. A split read that drops the link (timeout, EOF,
incomplete `s` reply) fails that poll tick, so a link that answers the frequency read but loses
every split read still reaches `PollingFailed` and the TX hard mute. If the startup reconciliation
itself drops the link, startup marks the link `PollingFailed` before publishing readiness, and the
poll loop's first successful poll clears it as a normal recovery.
Zero or malformed TX-frequency responses never clear a known split. Both `s` response lines are
consumed under one connection lock so concurrent CAT traffic cannot consume half a reply.
The gate still uses sampled state, not confirmed RF at key-time. FTdx10 confirmation of the read
verbs remains an operator follow-up; no on-air validation was possible in the implementation
container.

**PAN-208: the occupied interval must fit inside one allowed range.** The gate first checked the
low and high edges as two independent point queries. Point membership is OR across a
`custom_bands` entry's `ranges`, so a frame whose base tone sat in one range and top tone in the
next keyed across the excluded gap between them. Deferred from PR #446's Codex P1 thread
`PRRT_kwDORcJovs6s7i1s`; fixed by `pancetta_tui::app::tx_interval_out_of_band_plan`, which
requires `[floor(low), ceil(low + span)]` to sit inside ONE candidate range resolved from the low
edge (custom ranges are clipped to the band's global range, matching the point check). Every
caller of `tx_band_plan_mute_reason` gets it with no call-site change; the two refusal messages
are unchanged. Built-in region/global tables are unaffected: they give each band one contiguous
range, and inter-band gaps are far wider than the 175 Hz maximum span. Overlapping custom ranges
are not unioned: one range must contain the whole signal.

The QSO stall-evidence closure (`qso.rs`) is deliberately untouched; whether band-plan refusals
should suppress stall-escape counting is follow-up scope. The `coord_sim` fixture mirrors the gate
in its `drive_slot` chain using the re-exported real gate functions, exactly as it does for the
coalescer and arm gate.

## Coordinator-level QSO sim harness

`pancetta/tests/coord_sim.rs`: a durable, reusable `CoordSim` fixture that exercises the *coordinator's* TX gate + mock-rig PTT + multi-stream path, complementing the engine-level state-machine harness in `pancetta-qso/src/sim.rs`. It stands up a real `MessageBus`, a real `QsoManager`, a real `MockRig` behind a hamlib consumer (mirror of `coordinator/hamlib.rs`'s `SetPtt` handling), and the *real* shared `active_tx_qsos` set + `tx_policy` atomic. A scenario starts/advances QSOs via the manager's real entry points (`respond_to_cq_with` / `respond_to_caller` / `start_cq`), calls `pump_qso_events()` (a faithful mirror of `coordinator/qso.rs`'s populater — insert on `StateChanged→active`/`QsoCompleted`, remove on `Failed`/`QsoFailed`, forward `MessageToSend`→`TransmitRequest`), then `drive_slot(pending)` which replicates the worker's keying-decision chain — **policy hard-mute → coalesce (real `coalesce_transmit_requests`) → Step-4b gate (real `tx_qso_is_live` over the real set) → key/audio/unkey** — sending real `RigControl(SetPtt)` over the bus to the mock rig and **asserting at the rig level** (`mock.get_ptt() == On`, offset, release). **Determinism**: no `schedule_tx` UTC math and no slot sleep (that's unit-tested in `tx.rs::schedule_tx_tests`); only bounded ms `await`s — pass/fail never depends on wall-clock slot phase. A `Timeline` (keyed / dropped / per-slot offsets, mirroring `sim::Timeline`'s style + Display) carries the readable assertion helpers. Permanent scenarios: PTT-keys-for-scheduled-QSO (StateChanged-at-start fix), stale-TX-dropped-after-supersede (no PTT), coalesce-backlog (newest wins, older not keyed), two-simultaneous-QSOs on distinct freqs, TX-policy Disabled=silent / RespondOnly=in-progress-keys-but-initiation-suppressed / Full=keys, requested-offset-honored, manual-send-never-gated. Made testable by re-exporting `coalesce_transmit_requests` / `CoalesceEntry` / `resolve_required_parity` and widening `active_tx_qso_key` / `tx_qso_is_live` to `pub` from `coordinator/mod.rs` (visibility-only, behavior-preserving).

## Frames that never aired hand their keep-call bookkeeping back (PAN-75)

Every TX completion goes through `report_transmit_complete`. It preserves the
Autonomous completion and mirrors failures with a QSO id as
`QsoMessage::TxFrameNotSent` to the QSO component. That component calls
`QsoManager::roll_back_unsent_attempt`, reversing the matching keep-call's
`call_count`, `last_call_at`, rearm `stall_cycles` increment and `Sent` entry.
The one exception is the Step 0-dup pivot-duplicate drop
(`report_pivot_duplicate_dropped`): its payload already aired through the
earlier request's pivot, so the QSO keeps that attempt and the worker instead
reports the text the pivot replaced, which never aired as itself. The report
also carries the replaced frame's offset and, for single-frame requests, its
remote binding, because a pivot can change only those and leave two same-text
emissions. The rollback undoes the newest same-text emission that carried that
payload. If none did (an opening call or forward advance was replaced; those
have no ledger entry), nothing is rolled back, so the replaced frame stays
counted rather than risk removing the frame that aired.
A pivoted frame or multi-TX bundle refused before it airs (pre-PTT hard mute,
liveness or arm recheck, disarm, pre-slot clock jump) clears its pivot tombstones, so the
request that produced each pivoted frame stays queued and accounts for
itself; the worker reports the replaced frame to the QSO engine instead.

Pivot ownership rule (PAN-185): the tombstone decides which request reports
the QSO's outcome to Autonomous, so a tracked self-CQ settles exactly once. A
pivot targets only an intent whose `TransmitRequest` the bus confirmed queued
(`LatestTxIntent::request_queued`: the QSO forwarder publishes the intent
unqueued, sends the request checked, then marks it queued or withdraws it).
A refused pivot (tombstone cleared) sends Autonomous nothing; the queued
request reports its own outcome when it airs, is refused, or is discarded. A
pivot refused after a wait already absorbed that request settles as itself,
Autonomous told (PAN-649). A
keyed pivot (tombstone kept) reports, and the request it absorbed is dropped
silently by Step 0-dup or the backlog pivot-duplicate pass, each rolling back
the replaced frame. A Step 6/8 wait that drops it does the same: it clears the
tombstone and parks the replaced frame, which the worker rolls back at the
start of its next pass (PAN-649). Backlog coalescing settles every request it
drops as terminal or excludes for parity or frequency with both consumers: a
failed completion to Autonomous and a `TxFrameNotSent` with the request's own
attempt id, which
returns a keep-call frame's call to the budget so the engine's rearm can
re-emit it (PAN-279). Excluded requests are not requeued: a requeued
parity-excluded entry would anchor the next bundle on the other parity. A
request coalesced into a newer one for the same QSO rolls back its own attempt
with the QSO engine only, because the newer one reports to Autonomous; an
attempt-less coalesced request stays silent, since a text match could roll
back the survivor's attempt (PAN-279). An excluded request's failure can
settle a self-CQ before the QSO's next rearm airs, the same trade-off the
DX-parity hold already makes; staying silent instead would leave the self-CQ
pending forever when no fresh request follows. A request the TX channel never
accepted rolls back its ledger attempt through a self-addressed
`TxFrameNotSent`. An F8 abort keeps the
tombstone, so Step 0-dup later reports the replaced frame, unless a wait
already absorbed the request, in which case the parked rollback reports it
(PAN-649). Backlog coalescing consumes pivot duplicates before it picks the
newest request per QSO, so a
duplicate superseded in the backlog still reports its replaced frame. Since PAN-136,
multi-TX bundle items carry their own binding: a bundle pivot compares it alongside text
and offset, and reports the replaced frame's binding like a single-frame pivot.
If a rollback takes `stall_cycles` from the switch threshold back below it
before the coordinator's drain commits a stall offset action that attempt
raised, the commit is refused (`OffsetActionStallRolledBack`) until the streak
reaches the threshold again. Since PAN-182 the commit cannot come first: a
stall action commits only once its trigger frame's outcome is known. The rearm
whose emission brought the streak to the threshold records that emission as
the action's pending trigger, and `apply_tx_offset_switch` refuses a
stall-origin commit with `OffsetActionTriggerOutcomePending` while it is
recorded; the drain requeues the action like a PTT-in-flight refusal. The TX
worker mirrors every QSO frame that played out to the QSO engine as
`TxFrameSent` (sibling of `TxFrameNotSent`, sent after PTT release, never on a
key-down path), which releases the hold, so the next drain commits; a
`TxFrameNotSent` instead clears it and the revocation above refuses the
action. The release matches the aired frame's text, offset and binding, so a
pivot that aired a same-text frame elsewhere cannot release a hold its
replaced frame's not-sent report is about to revoke, and `TxFrameSent` carries
its post-playback report time, which must not precede the own-parity slot the
trigger feeds: keep-calling repeats the same frame every slot, and a rearm late
in its own slot trips the threshold for the next one while the current slot's
identical frame is still playing; if the trigger is rolled
back while a PAN-128 same-slot twin survives, the hold moves to the twin. Later
re-raises on the same streak leave the hold alone (re-arming it every slot
could keep it from ever releasing) unless it has expired: a trigger left
unreported for four slots (a frame dropped with no report, such as on
shutdown) is refused as `OffsetActionTriggerOutcomeExpired` and dropped, never
committed, and the next re-raise arms a fresh hold. Operator `u` nudges are
never held. Every stall reset (commit, forward advance) clears the hold. Since PAN-128 each attempt records the
own-parity TX slot its emission feeds, derived with the TX scheduler's own
current-slot acceptance rule (the CURRENT slot while inside the worker's
PAN-117 queue-time acceptance cap — mode-scaled `tx_late_max_ms` minus the
mode-scaled base coalesce window minus the safety margin, mirrored as
`keep_call_acceptance_cap_ms` — else the first own slot strictly after —
a PR-review follow-up; attributing an in-window emission to the next own
slot instead split one real TX opportunity across two ledger keys and both
incremented, firing the switch one transmission early). That rule is only a
prediction (PAN-223): the worker decides from the instant it dequeues the
request, so an emission inside own slot S's cap that reaches the worker after
the cap (or waits in its queue) airs in S's successor, the slot the next
off-parity rearm also books, and one TX opportunity counted twice. The worker
now reports `QsoMessage::TxFrameScheduled { qso_id, attempt_id, target_slot }`
durably once each frame's `TxSchedule` is final (after the defer-time liveness
drop, before Step 4's PTT wait, for every single request, bundle item and
re-key pass), and `QsoManager::record_scheduled_tx_slot` re-keys that attempt
to the worker's `target_slot`. A re-key moves or removes a count and never adds
one: an uncounted attempt stays uncounted, a counted one hands its old slot's
count to a surviving same-slot sibling (the heir rule below), or, when another
attempt already counts the worker's slot, its count is the duplicate and is
released exactly as a no-heir rollback releases one (decrement, revoke, hold
re-point; one shared helper), else the count moves with it. A held stall
trigger follows its attempt, so a frame that aired before the worker's slot
cannot release it. Reports converge in either order relative to the
successor's rearm. Rejected alternative: counting only on worker reports,
which would move the threshold check, action raising and PAN-182 trigger
arming out of the rearm. Known residual: an attempt the worker coalesces away
(newest-wins, PAN-75) is never scheduled and keeps its prediction; that needs
the worker blocked over a slot on another QSO's frame, so only
`max_concurrent_qsos > 1` (default 1) can reach it — follow-up "Absorbed
keep-call attempts should take their surviving request's scheduled slot".
Pivoted-in attempts and in-flight duplicate drops also keep their prediction,
which can only name the same slot as, or a later slot than, the frame that
carried them, so they never fire the switch early. When a
payload-scoped rollback removes the
attempt holding a slot's count while a same-slot sibling survives, the
count is handed to that sibling instead of being decremented (the slot still
has a frame that can air), and `resend_last_tx`/offset-switch retransmit
attempts (which record no slot) never count and never inherit one. Rejected
alternatives: gating on the CURRENT slot's parity matching `tx_parity`
undercounts (a 20 s emission gap can skip our slot entirely and the first
rearm's count would depend on phase), and a single `last_counted_tx_slot`
ledger field wedges when the counted attempt is rolled back (the field would
still claim the slot was counted).
Rearm, explicit resend and operator offset-switch retransmits record attempts.
A forward advance or committed offset switch clears the remembered stall
contributions too — each attempt's increment AND its slot key, so the heir
hand-off can never cross a reset — so a delayed failure cannot subtract from
a newer streak.
Relinking stamps preserves any intervening forward advance.

The ledger keeps a separate `last_emitted_at` anchor. Rearm pacing uses the later
of that anchor and `last_call_at`; rollback never changes the anchor. TX cadence,
coalescing order, parity and frequency selection therefore stay unchanged.

Correlation is by attempt identity first (PAN-183): every QSO-engine emission
gets a `TxAttemptId`, ledger attempts record theirs, and the report of a frame
that never aired carries the id of the emission that frame came from. A report
with an id reverses exactly that attempt, within four slots and at most eight
attempts per QSO; an id with no surviving attempt (including an opening call's
or an advance's, which record none) is a no-op and never falls back to content
matching. Reports without an id (frames from outside the QSO engine) keep the
newest matching `(qso_id, message_text)`, narrowed by the replaced frame's
payload on a pivot. Expired or unmatched
reports and terminal QSOs are no-ops. The ledger is shared across manager
clones, pruned on rearm and rollback, and never persisted.

The same accounting rule covers cap truncation, F8 abort, supersede, arm or
identity refusal, hard mute, PAN-141 hold, PAN-114 clock-jump drops, and
encode/PTT failure. This supersedes the PAN-141 spec's accepted tradeoff that a
held cycle spends a call. Existing time watchdogs and caps for counted calls
still apply. A failure can also mean an interrupted, partial frame; it is not
counted as a completed transmission.

The manual call-count cap waits for the frame that reached it. While any
keep-call attempt for the QSO is still inside the four-slot rollback window,
`check_timeouts_at` does not retire it on the call cap; rearm already stops at
the cap, so nothing new airs meanwhile and the time watchdog still applies. If
that final frame is reported unsent, `call_count` drops below the cap and
keep-calling resumes. Before this, the watchdog retired the QSO on the same
tick its re-call reached the cap, so the cap-reaching frame never aired and an
unsent report for it found no active QSO. Retirement on the call cap now lands
up to four slots after the last call.

Rollback reports travel the bus's durable tier (PAN-185):
`send_message_durable` parks `TxFrameNotSent`, `TxFrameSent` and
`TransmitComplete` on a bus-owned lane when the Qso or Autonomous channel is
full, and those loops read the lane through their `DurableInbox`. A parked
report keeps its place behind the channel backlog that preceded it — the
inbox yields it once that backlog has been read, before anything sent later,
so ordinary traffic refilling a freed slot cannot starve it past the
retention window below. The lane belongs to the bus, so it survives a
restart of either
component; after a Qso restart the parked reports name QSOs the new manager
never had and are no-ops. Limits: a lane holds at most 4096 messages
(`DURABLE_LANE_CAPACITY`; past that the report is dropped, logged and
counted), and a rollback still finds nothing once it is processed more than
four slots after the attempt (the unsent-attempt retention window).

Shutdown aborts deliberately send no rollback. The TX and QSO loops stop on the
same global flag, and shutdown persists no active-QSO state. Adding a bus await
on that exit path would not preserve any observable accounting.

The opening call remains counted as one. Manual-regression re-sends, mid-TX
duplicate drops and attempt-less coalesced requests keep their existing
accounting because those paths have no matching ledger entry or QSO failure
report. A pivot duplicate keeps its own attempt and rolls back only the frame
the pivot replaced. A folded request whose attempt id a retained, excluded or
truncated entry still carries is left to that entry. Backlog coalescing rolls
back every other request it truncates, drops as terminal, excludes for parity
or frequency, or folds into a newer request, with that request's own attempt
id (see the pivot ownership rule above, PAN-279). A single-frame supersede
reports the frame it abandons whether it re-keys (`Replace`), folds it into a bundle (`Bundle`) or is too late to
(`NotViable`). A superseding request that is too late to re-key, or a bundle a
single-frame re-key cannot fold, comes back inside `NotViable` and is requeued
at the front of the TX inbox, so it airs in its own next slot (PAN-279). Only
the over-cap request of a multi-TX supersede is still dropped (requeueing it
behind the preserved bundle livelocks); it reports as not sent. The single
frame a multi-TX `Bundle` collision fallback requeues keeps the new request's
own `tx_parity`, as a `Replace` or `NotViable` successor does, so an Auto station
cannot re-resolve it mid-slot to the opposite parity (PAN-645). Rule D6
(PAN-279) decides each abandoned in-flight frame's Autonomous outcome in every
supersede outcome: a frame the successor carries unchanged is not settled; a
frame whose QSO the successor carries settles with the QSO engine only, because
the successor owns the QSO's Autonomous outcome; every other frame also fails
to Autonomous. A multi-TX supersede reports in-flight items it abandons as too
late (`NotViable`), on a `Bundle` (including its collision fallback) or on an
identity conflict. On `NotViable` it skips items the
re-enqueued bundle carries unchanged under the same authorization, and reports
the rest with their own offset (plus the old binding after an authorization
change) so the rollback cannot hit the replacement's attempt. Offsets within
0.5 Hz count as unchanged, and items count as carried only once the
re-enqueued bundle is confirmed queued. Rollback emits no new snapshot or QSO event; the existing status panel
and remote snapshot fields show corrected values on the next normal push.

### Attempt identity (PAN-183)

Text matching could pick the wrong attempt when two attempts in the window
render the same text: a failed keep-call rearm whose newer twin is an
operator's explicit resend gave up the resend's entry and kept its own stall
increment and `Sent` entry, which could trip the stall offset switch a cycle
early. The id now travels with the frame:

- `QsoEvent::MessageToSend::attempt_id` names the ledger attempt for the
  three ledger-recorded emissions (keep-call rearm, explicit resend,
  offset-switch retransmit). Opening calls and advances get a fresh id that
  matches no attempt, so their failure can no longer take a newer same-text
  resend's entry either.
- The QSO loop copies it onto the `TransmitRequest` and the `LatestTxIntent`.
  The coalescer keeps each entry's own id on every request or bundle item it
  rebuilds, and each `TransmitRequestItem` carries its own. A multi-TX bundle
  has no bundle-level id.
- A key-time pivot adopts the intent's id with its payload and records the
  replaced frame's id beside its text and payload, so a pivot-replaced report
  rolls back the replaced attempt. A `Replace` or `Bundle` supersede re-keys or
  re-enqueues the new request under that request's own id.
- Every `TxFrameNotSent` carries the failed frame's id, or the replaced frame's
  on a pivot. `TransmitComplete` now carries the same `attempt_id` (PAN-279),
  but Autonomous still settles a self-CQ by `qso_id`, under the ownership rule
  above, which PAN-279 extends from pivots to supersedes. Both messages are
  built only in `coordinator::tx_outcome` (`settle_unaired_frame`,
  `settle_aired_frame`).

The same mechanism closes two PR #419 review threads. An identity-conflict
supersede reported abandoned bundle items without their binding, so a
same-text, same-offset rollback could select the newer, differently bound
attempt (thread 4244657620). And applying a mixed bundle's folded `Remote`
binding to every abandoned item could miss a local item's entry (thread
4244657622). Both now report each item's own id. The PAN-182 stall-trigger
hold compares ids when its trigger is rolled back; its release on an aired
frame still matches content within the trigger's own slot.

## Fox-admitted QSOs keep their TX slots after Fox mode is turned off (PAN-76)

Turning Fox mode off (`SetFoxMode { on: false }`) clears `fox_mode` and
cancels only `CallingCq` QSOs. The Hound exchanges Fox mode admitted keep
running, but the TX worker's base ceiling (`effective_max_concurrent_qsos`)
falls straight back to `autonomous.max_concurrent_qsos`. Before this fix the
next same-parity backlog kept one Hound and truncated the rest every slot
until they timed out. A floor at `active_tx_qsos.len()` was tried and reverted
in PR #348 rounds 4-5: that set cannot tell a Hound from an ordinary over-cap
manual QSO, so the floor let a manual pileup through.

**What the set holds.** The coordinator owns
`fox_admitted_qsos: Arc<RwLock<HashSet<String>>>` (canonical
`active_tx_qso_key`s). The QSO component writes it at the only two places Fox
mode opens QSOs: the Fox CQ the engage arm starts, and every caller
`maybe_answer_caller` answers while its capacity check saw `fox_mode` set. The
CQ is included because a Hound calling within 15 Hz of it
(`FREQ_TOLERANCE_HZ`) converts the CQ QSO itself into that Hound's exchange,
and `maybe_answer_caller` then skips the Hound. No manual open path
(`StartQso`, `RespondToCaller`, `EngageHound`, `StartCq`, `CallStation`) or
the autonomous operator writes it.

**Lifecycle.** Entries leave at exactly `active_tx_qsos`'s removal points: a
`StateChanged` into `Failed`, `QsoFailed`, and the end of the 45 s
completed grace (`COMPLETED_QSO_REWORK_GRACE`). The grace matters because a
completed Hound's final RR73/73 airs inside it. A Fox CQ the disengage
cancels also leaves the set right there, before the forwarder sees the
cancel; otherwise an immediate re-engage reads it as a Hound in its grace.

**Coalescer rule.** `coalesce_backlog_into` passes the unraised ceiling plus
the set to `coalesce_transmit_requests_with_fox_priority`. Fox-admitted
streams are ordered before the other QSO-keyed streams, so they anchor the
bundle parity and win frequency-conflict tie-breaks, and the QSO cap is raised
to the number of Fox-admitted streams present in this backlog. Only ordinary
streams are truncated (and reported unsent through PAN-75). The cap counts
presence, never the set's size: Hounds idling in their grace window with no
frame would otherwise lend their slots to an ordinary pileup, which is round
5's regression in a narrower form. With no Fox-admitted stream present the
outcome equals `coalesce_transmit_requests`.

**Supersede ceiling.** The four mid-TX supersede sites pass
`supersede_max_concurrent_qsos(effective, live_fox_admitted_count(..))`,
where live means in both the Fox set and `active_tx_qsos`. The ceiling is the
live Fox-admitted count on top of the normal cap, the coalescer rule's shape,
so a mixed in-flight bundle (Hounds plus ordinary QSOs admitted under the
normal cap) stays under it and a Hound's fresh frame folds in. A ceiling of
only the larger of the two collapsed that bundle to the refreshed stream and
later keyed the stale Hound frame. A supersede never adds a QSO stream
(`classify_incoming_during_tx` supersedes only for an in-flight QSO or a
manual send), so the ceiling never admits more than the coalescer already did.

**Fail toward today.** A poisoned `fox_admitted_qsos` lock reads as empty and
`live_fox_admitted_count` returns 0 if either lock is poisoned, so TX never
becomes more permissive than the plain cap. Stale keys (a QSO that went
terminal before the insert, or a Qso-component restart) are inert for the
same presence/intersection reasons and are not pruned.

**Why not tear Hounds down on disengage.** A Hound that has sent its R-report
is one RR73 from a logged contact; cancelling it costs the chaser the QSO.
Letting the existing watchdog and grace drain each Hound needs no new
teardown policy, and the protection ends on its own as entries leave the set.

**Re-engage bound.** A Hound that converts the Fox CQ skips
`maybe_answer_caller`'s cap, so each extra Fox CQ could add one protected
stream. Turning Fox mode back on before earlier Hounds finish, or engaging it
twice, used to start another CQ every time; enough cycles grew the tracked
population past `MAX_RETAINED_TX_STREAMS` (8), and the coalescer's hard clamp
then cut a protected Hound. The engage arm now counts the Fox-admitted QSOs
first (`fox_admitted_split`). It starts no CQ while a Fox CQ is still calling,
or while Fox-admitted Hounds already number `fox.max_streams` or more. Those
Hounds are the active ones plus completed ones still in their 45 s grace:
they have left `get_active_qsos()`, but their final RR73/73 may not have aired,
so a fresh set of Hounds on top of them could still hit the clamp.
`fox_grace_hound_count` reads the grace from the QSO manager's own record (a
completed QSO stays in its map with `completed_at`; cancelled and failed ones
leave it), not from `active_tx_qsos`: a Hound opened already complete counts
the moment it opens, before the event forwarder runs, and a stale Fox-set key
cannot hold the CQ off. `fox_mode` still turns on, and the status line says no new CQ was
started. `maybe_answer_caller`'s Fox capacity check counts the same
grace-period Hounds (`fox_grace_hound_count`) on top of
`active_caller_qso_count`, so a CQ started while some are finishing cannot be
followed by a full fresh set of Hounds. Together these hold TX-live
Fox-admitted QSOs to `fox.max_streams + 1` (at most 8), the same as a single
engage.

**PAN-386 spacing and multiplexing.** In FT8 Fox mode every Fox-admitted
stream sits on a 60 Hz slot in 300-900 Hz. The coalescer and the modulator
(`pancetta_ft8::modulate_multi_tx_with_guard`, 9 Hz guard) accept two
Fox-admitted streams 59 Hz apart (`pancetta_qso::FOX_MIN_SEPARATION_HZ`). Any
pair that includes an ordinary stream keeps the 75 Hz minimum. Type 0.1
pairing of an RR73 item with a report item happens only at encode time, in
`encode_and_modulate_multi_tx_with_fox`, after coalescing; each item keeps
its own attempt id and outcome report. See `docs/DECISIONS/modes.md`.

**PAN-78.** PAN-78's admission cap decides whether a new QSO may open; PAN-76
decides which open QSOs keep their TX slots. While Hounds finish, a new
ordinary QSO is refused at admission (with PAN-78) or held at TX by the
coalescer rule (without it), so an ordinary pileup stays capped either way.

Tests: `coordinator::tx::coalesce_tests::pan76_*`,
`coordinator::tx::fox_admitted_ceiling_tests`,
`coordinator::tx::supersede_rekey_tests::pan76_supersede_refresh_of_one_hound_bundles_with_the_other_two`,
`coordinator::qso::fox_admitted_tracking_tests`, and the real-component
`coordinator::qso::respond_to_caller_admission_tests::pan76_fox_disengage_keeps_admitted_hounds_on_air`
(AC1), `pan76_unanswered_fox_cq_leaves_the_fox_set_on_disengage`,
`pan76_never_fox_manual_pileup_is_still_capped` (AC2),
`pan76_fox_reengage_starts_no_cq_while_finishing_hounds_fill_the_cap`,
`pan76_fox_reengage_counts_hounds_in_their_completed_grace`,
`fox_admitted_tracking_tests::pan76_hounds_in_their_completed_grace_fill_the_fox_cap`,
`pan76_stale_fox_keys_do_not_fill_the_fox_cap`
`supersede_rekey_tests::pan76_supersede_refresh_of_a_hound_in_a_mixed_bundle_keeps_every_stream`
and `pan76_fox_off_and_straight_on_starts_a_fresh_cq`.

## UTC re-anchoring after sleep/wake and clock steps (PAN-114, 2026-10-10)

PAN-72 had already replaced the autonomous loop's one-shot `interval_at` anchor with a 250 ms poll
that re-reads `UtcTimestamp::now()` (jiff), so a **forward** jump re-anchored on the next poll. A
**backward** step still broke three components. Measured on `0823dd2` with scratch reproductions:
0 autonomous slot ticks in 599 s after a 600 s step (expected ~40); the next DSP decode window
613 s away; the TX worker's Step 6 sleeping 600.08 s with PTT keyed; and after a forward jump
during the pre-PTT wait, a frame keyed 4.50 s into its 12.64 s waveform (5 s jump) or skipped as an
"internal scheduling error" (1 h jump).

**One invariant, one classifier.** Every slot deadline is "the next boundary strictly after some
`now`", so a healthy deadline is never more than one period ahead of the wall clock and a consumer
polling it is never more than one period late. Anything outside that band is a wall-clock jump.
`pancetta-core/src/slot_clock.rs::classify_deadline_jump` returns `WallClockJump::Backward`/`Forward`
outside the band and `None` inside it, so no-jump timing stays byte-identical (FT8 invariant). The
same module holds `ClockStepDetector` (wall-vs-monotonic divergence ≥ 250 ms; NTP slew is ≤ 0.5 ms/s)
used by the clock-skew monitor.

- **Backward threshold is exactly one period** (D2). A healthy deadline is ≤ one period ahead, so the
  check never fires without a jump. Re-firing a wall-clock label after a backward step is harmless:
  `AutonomousOperator::decide()` re-reads `Utc::now()` and the slot manager only checks parity.
- **Autonomous tick** (`coordinator/autonomous.rs`): `poll_slot_deadline_mode_aware` re-anchors a
  deadline more than one *tracked* period ahead (after the existing PAN-72 mismatch branch).
  `SlotTicker` replaces the two loose locals and classifies against the deadline's own period, so a
  FT8 → FT4 switch is never reported as a jump. On a forward jump the tick clears `slot_messages`
  before the cqdx spot report and the operator feed (D3): those decodes are at least a slot old.
- **DSP decode trigger** (`coordinator/dsp.rs::reanchor_decode_window`): re-anchors on either jump.
  A forward jump also flushes `ft8_buffer` like a band change (D4), because the buffer spans the
  discontinuity; `bin_history` is kept. A backward step only re-anchors (the audio is continuous).
  Because the window (12.64 s FT8, 5.04 s FT4) is always shorter than the slot, a buffer refill after
  a flush can never be misread as a jump; an audio start-up delay of more than (slot − window) can
  cost one extra flush of a window whose boundary is already more than a slot stale.
- **TX worker pre-PTT wait** (`coordinator/tx.rs::wait_for_ptt_instant` / `ptt_wait_step`, both
  arms' Step 4; replaced by PAN-483's resync rule, see "One UTC slot clock"): re-reads the wall clock every ≤ 50 ms chunk (D5). It drops the frame only if the
  PTT instant is now more than two periods away (backward step; `schedule_tx` never targets
  further), or if the wait started before the PTT instant and finished more than
  `tx_late_max_ms_effective` past `target_slot` (forward jump). A request that was already a late
  start when the wait began keeps the old path exactly; a forward jump that lands inside the
  late-start policy ships as a policy late start.
- **PTT hold bound** (`ptt_hold_exceeds_bound`, both arms' Step 6, D6; replaced by PAN-483's
  resync rule): if `to_slot` exceeds
  `ptt_lead_ms` + `PTT_HOLD_SLACK_MS` (1000 ms) with PTT keyed, PTT is released first (the
  `AbortedByDisarm` pattern, including the pivot-tombstone cleanup) and the frame is dropped.
  Nothing reassigns `schedule` between Step 4 and Step 6, so the bound only trips on a step.
- **Drop reporting** (`drop_frames_for_clock_jump`, D7): target `tx.policy`, Warn, text
  "dropping stale TX after a {±secs} s clock jump: '…' — next frame uses the current UTC slot", so it
  counts in the TUI's session TX-drops tally next to the existing stale-TX drops, plus one failed
  `TransmitComplete` per frame (through `report_transmit_complete`) so a self-CQ rolls back and the
  frame's keep-call accounting is reversed (PAN-75) while the attempt is inside the four-slot
  rollback window; a longer forward jump leaves it counted. The QSO engine re-emits on its own timers.

Out of scope: no QSO teardown on a clock step (the engine's timeouts retire stalled QSOs); no
queued-call TTL change (PAN-289 later made its age the larger of monotonic and wall-clock elapsed time, so a backward NTP step still cannot extend it); no station-wide
median-DT clock estimate (it mixes our clock error with audio latency and other stations' errors);
no TX inhibit on large skew (a product decision for its own ticket). The in-session skew monitor is
recorded in `config-and-platform.md`, its title-bar chip in `tui.md`.

## One UTC slot clock (PAN-358, 2026-11-22)

**First slice.** `pancetta_core::SlotClock` is one cloneable clock owned by the coordinator over
the same `active_slot_ns` atomic. Each read samples the wall and monotonic sources under one lock
and records a numbered `ClockEvent` when they diverge by 250 ms or more (`CLOCK_STEP_THRESHOLD_MS`),
so a reading whose time is post-step always carries the post-step epoch. A step of 1 s or more
(`SLOT_RESYNC_THRESHOLD_MS`) is also a resync. This replaces the PAN-114 deadline-band classifier
(D2) as the detector for the consumers that now read the clock; its blind zone depended on where
in the slot the step landed.

- `pancetta_core::slot_timer::SlotTimer` is the old autonomous `SlotTicker` moved to core, with the
  PAN-72 Fix B and PAN-133 rules unchanged. A resync re-anchors it to the first phase after the
  event's `observed_at`, without firing (replaces PAN-114 D3 "fire once" for the autonomous
  tick); a deadline more than one period late with no step re-anchors as `Lagged`.
- The autonomous tick reads the clock, clears `slot_messages` on a resync or lag in either
  direction, and passes the reading's `now` to the operator's decode feed, whose untracked-parity
  fallback now uses that `now`.
- The DSP decode-window cutter reads the clock through its own `SlotTimer` at the decode phase
  (replaces PAN-114 D4 and `reanchor_decode_window`). A resync in either direction, or a deadline
  more than one slot late with no step, re-anchors the window without emitting, flushes the buffer,
  bumps the overload capture epoch and invalidates sweep captures; the WARN on
  `pancetta::slot_clock` says which. A sub-second step keeps buffer and deadline. The overload
  measurement's slot index counts the active period, not 15 s.
- The clock-skew monitor has no detector of its own. It reports the clock's events: steps of 1 s or
  more keep the "re-anchored to UTC" text, smaller ones read "under 1 s, slot timing kept".
- `coordinator/slot_clock_driver.rs` reads the clock every 250 ms and publishes each new event on a
  `watch` channel. The queued-call TTL task runs a pass on each event as well as every 15 s.
  Queued calls are stamped with `ClockStamp` from the same clock; the PAN-289 age rule is unchanged.
- The QSO watchdog reads the clock through `QsoManager::set_slot_clock` and has no detector of its
  own. `watchdog_pass` resets active budgets (PAN-296, unchanged policy) when the clock's epoch moved,
  anchored at the latest event's `observed_at`, so the budget runs from the step whichever reader saw
  it first. `ClockStepDetector` is deleted.
- `pancetta/tests/slot_clock_invariant.rs` keeps the deleted per-site items out of the scanned crates
  and checks that each consumer above stays wired to the coordinator's clock.

- The TX worker reads the coordinator's clock (PAN-483; replaces PAN-114 D5 and D6). At dequeue,
  `request_received_at` and the frame's scheduled resync epoch come from one read; a mid-TX re-key
  takes the epoch read just before its supersede. `resync_since` (`tx/ptt.rs`) reports the latest
  resync event's real step once a reading's resync epoch differs from the scheduled one. The
  pre-PTT wait (`ptt_wait_step`) drops such a frame even when its PTT instant is still ahead; Step
  4d drops it before PTT-on from the same read as the key-time gate; Step 6 checks before and after
  the hold and releases PTT first ("Clock-step PTT hold guard"). A step under 1 s never drops a
  frame, and a frame whose audio is playing finishes — a wall step alone, with no suspend gap
  (PAN-644). The two-period band, the late-forward rule, `PTT_HOLD_SLACK_MS` and
  `ptt_hold_exceeds_bound` are gone. The cost is one retry cycle for a
  frame whose slot was still ahead.
  PAN-484 deleted `classify_deadline_jump` (no caller left) and added the TX worker's former
  checks, its wiring and a ban on direct `SystemTime::now`/`Timestamp::now` reads in
  `tx/worker.rs`, `tx/ptt.rs` and `tx/supersede.rs` (one PTT-admission stamp exempt) to
  `pancetta/tests/slot_clock_invariant.rs`. PAN-489 added `tx/gate.rs` and `tx/bundle.rs`
  (the DX-parity gate) to that ban.

## A host suspend stops a keyed transmission (PAN-644, 2026-12-31)

PAN-483's "a frame whose audio is playing finishes" holds for a wall-clock step alone (an NTP
step: the audio device never stopped, so the frame is still on the air at the right audio phase).
It does not hold for a host suspend: on Linux and macOS the monotonic clock behind
`tokio::time::Instant` (and `std::time::Instant`) stops counting while the host sleeps, so the
Step 8 playback wait, the tune wait and the drive-calibration segment wait all froze with the
process — on wake the rig stayed keyed, the remaining audio resumed at an arbitrary point in the
slot, and the attempt reported as sent. A 4 s-into-playback frame suspended 60 s unkeyed 9.19 s
after the injected wake (the natural end plus tail) with no flush and `success=true` (the
baseline probe, `host_suspend_tests` module doc).

- **Detector** (`suspend_gap_since`, `tx/worker.rs`): the positive excess of suspend-aware elapsed
  over monotonic elapsed, both read through the injected `arm_clock` (`ArmTime`, the remote arm's
  PAN-97 clock: Linux `CLOCK_BOOTTIME`, Apple `CLOCK_MONOTONIC`). A wall step moves neither
  clock, so it produces no gap by construction. The baseline is sampled immediately before each
  key-down's synchronous PTT-on dispatch — including a supersede re-key's — so a suspend between
  the key-down and any later poll is measured from the key-down, not from the wait's start.
  Negative differences (a suspend-aware read behind monotonic) saturate at zero; the threshold is
  `SUSPEND_GAP_THRESHOLD_MS` = 250 ms, above the two-read sampling jitter and below any suspend a
  keyed rig would care about.
- **Where it runs**: inside the shared Step 6/8 wait
  (`interruptible_sleep_or_supersede_with_clock`) on every 50 ms poll and on the terminal sample
  (a gap first observed after the deadline is a suspend, not a normal completion), ordered after
  shutdown, the operator halt and the remote arm gate — so those outcomes keep priority, a
  suspend that also expired the arm still takes the audited disarm outcome, and a queued
  superseder stays queued — and before any inbox work. The key-down baseline is additionally
  re-checked at the final handoff before Step 7's audio enqueue
  (`suspend_or_disarm_at_handoff`), so a suspend between the hold and the enqueue cannot start
  the old frame's audio on wake. The tune and calibration carriers wait through
  `interruptible_sleep_suspend_aware`, the same 50 ms polling plus the same gap test, including
  its terminal sample; the calibration also re-checks the baseline before starting each segment.
- **What happens on wake** (`SleepOutcome::HostSuspended(gap)` → `on_sleep_outcome`): PTT is
  released FIRST through `PttGuard::release` ("Host suspend mid-TX", I12) — on wake the rig may
  have been keyed through the whole suspend. In playback, one bounded (250 ms) stop flush of the
  unplayed samples (PAN-642's `flush_stopped_audio_confirmed`, `StoppedAudio::HostSuspend`)
  follows, then every attempt settles as a failed `TransmitComplete` with a `TxFrameNotSent`
  (`report_transmit_complete`); an interrupted frame is never reported sent, and a pending or
  failed flush acknowledgement cannot turn it into a success. Pre-slot, no waveform from this
  key-down has queued, so there is no flush: the pivot unwind and unaired settle follow the
  disarm pre-slot pattern (`report_unaired_frame`, I28) so a still-queued producing request stays
  eligible and owns its Autonomous outcome; when the wait already absorbed that producer, the
  interrupted frame settles as itself and the replaced attempt rolls back once through the
  existing absorbed-pivot drain (PAN-649). A tune takes the existing stop sequence (release,
  `TuneStop` flush) and emits no frame outcome. An interrupted drive calibration unkeys through
  the existing "Drive calibration unkey" release, takes one bounded stop flush (the normal
  empty-buffer teardown is bypassed), discards every reading, saves nothing and reports
  "Drive calibration stopped — host suspended; nothing saved" through the `tx.drive`
  diagnostic.
- **Platform limit**: `ArmTime::suspend_aware_ms` falls back to a process-origin `Instant` on
  Windows (PAN-687 tracks a Windows clock source), so the detector never fires there; this ticket
  covers Linux and macOS. The rig keyed during the suspend itself is outside software control on
  a suspended host, and no sleep inhibitor is taken (the owner declined one); only the post-wake
  unkey is in scope. PAN-686 makes the Hamlib PTT watchdog count keyed time on both the
  monotonic and the suspend-aware clock, so a manual key-down (`p`) held across a suspend is
  unkeyed within about one 1 s watchdog tick of the wake, and a frame the worker already
  released may see a second, harmless PTT-off from the watchdog.
- **Golden**: `SleepOutcome::HostSuspended` shares the operator-halt handler body, so the abort
  golden's 20 base cells are byte-identical and two new playback cells
  (`[Single/Playback/HostSuspend]`, `[Bundle/Playback/HostSuspend]`) match the corresponding
  operator cells' bus events.
- **Open check, per the owner**: no real host was suspended. A real Linux/macOS suspend should
  confirm the physical PTT-off latency within 1 s of wake (measured here at the simulated rig
  route), that the output callback applies the pending flush after wake, and whether the USB CAT
  link or audio stream must reopen.

**PAN-477: the remaining slot math.** The sites PAN-358 left on their own clock or on FT8's 15 s
slot now read the shared grid, or say in code why they must not:
- Decode parity: each `DecodeWindow` carries the slot the DSP cut it from (`WindowSlot`, from
  `dsp::decode_window_slot`, the timer deadline minus the decode phase). The decoder stamps parity,
  the desense slot, the cross-time record's `slot_ns` and the A7 query from it and reads no
  active-period atomic. A receipt read from the shared clock would not do: after a +7.5 s FT4 step
  it still lands in the next slot. Residual (D3): the desense slot start is now the exact boundary,
  up to one forward timeout plus one queued window earlier than the old receipt-based value.
- A7 seed age (D5): entries carry their DSP slot start; age is
  `(query_start - entry_start).div_euclid(slot_ns)` on the query's period, an entry from a later
  slot (a backward resync) is dropped, and LRU follows insertion order. FT8 results are unchanged;
  FT4 no longer returns 3-slot-old seeds.
- Always-answer caller key (D6): `(timestamp - decode_phase).div_euclid(slot_ns)` on the shared
  clock's period, moved one slot back when the decode's parity says so. Residual: the bus carries
  `pancetta_ft8::DecodedMessage` (stable API), so the key cannot read the DSP's slot directly.
- Keep-call TX slot: `pancetta_qso::tx_slot::tx_target_slot` is the one current-slot rule;
  `schedule_tx` and `keep_call_tx_slot` both call it and the TX worker's acceptance cap delegates to
  it. A mode switch or provisional-parity correction can still change the slot an emission maps to.
- The FT8-only autonomous parity helpers with no production caller are deleted.
- Replay pre-roll (D9): waits on the shared clock for the active period's next boundary, polling
  every 50 ms, and retargets to the next boundary when a forward step or stall carries the wall more
  than 250 ms past it. A mode switch during the wait that leaves the target off the new period's
  grid moves it to that period's next boundary; an on-grid target is kept (PAN-500). Residual:
  lateness under 250 ms is not a step, and a step or mode switch after the feed starts is not
  realigned.
- TUI QSO timing row: follows the active mode's period and decode point (FT8 unchanged); it reads
  the wall clock once per render, as the title chip does, because the TUI has no `SlotClock`.
- FT8-only by decision: raw 48 kHz capture (`config-and-platform.md`, raw capture decisions 3 and
  6; its batch wall time now comes from the shared clock) and the receive-gain sweep (refused
  outside FT8, aborted on a mode change; its slot math is named FT8 math and reads the shared clock).

## Refusing to key TX frames too late in the slot to decode (PAN-117, 2026-10-15)

Six-lane review L5 H-7: the `tx_late_max_ms` default was 8000 ms, past the mathematical floor of
decodability. The key-time cursor (`pad_and_cursor_for_target`, refreshed from a fresh
`Utc::now()` in both worker arms) had no policy bound of its own — only the ~12.64 s
waveform-length defense followed — and the one genuine late re-check (PAN-114's `ptt_wait_step`,
D5 above) only fires when the pre-PTT wait *started* before the PTT instant. So a frame that
queued inside the cap but slipped past it through the coalesce wait, encode/modulate and gate
awaits was keyed anyway.

- **Default lowered to 3000 ms** (`default_tx_late_max_ms()`, `impl Default`, `defaults.toml`),
  with the corrected math everywhere the old "8 s leaves two of three Costas arrays" rationale was
  repeated. At 8000 ms elapsed the cursor sits at 7500 ms = symbol 46.9: Costas #1, all of data
  block 1 and Costas #2 are gone; 25 of 58 data symbols remain = 75 coded bits, fewer than the 91
  information bits LDPC(174,91) needs — recovery is impossible no matter the SNR (only the third
  Costas array survives, not "two of three"). The hard floor for any decodability is 31 of 58 data
  symbols (93 ≥ 91 bits), i.e. elapsed ≤ ~5940 ms. At 3000 ms both surviving Costas arrays and
  49/58 data symbols (147 bits) air with ~10.1 s of audio — the six-lane review's suggested bound
  with margin on both the practical (two sync arrays) and mathematical cliffs. FT4/FT2 effective
  caps keep deriving proportionally (`tx_late_max_ms_effective`, unchanged): 1500 ms and ~640 ms.
  Operators who set the value explicitly keep it; it is now honored at key time too.
- **Key-time check, both arms** (`key_time_too_late(now, target_slot, late_max_ms)`): elapsed
  `now - target_slot > tx_late_max_ms_effective` denies. The boundary is inclusive on the key
  side, mirroring `schedule_tx`'s queue-time `mstr <= tx_late_max_ms`; a deferred target (slot in
  the future) is naturally not late. Single-TX: a third `FinalGateDenial` variant,
  `TooLateToDecode { elapsed_ms, late_max_ms }`, returned by `key_time_gate_denial`. Multi-TX: a
  bundle-level check in the Step 4d region — the whole bundle shares one slot — taking the same
  whole-bundle unwind. In both arms the check runs LAST, after the liveness/DX-parity gate, the
  hard mute and the remote-arm recheck, immediately before the `SetPtt{true}` send, so its
  `Utc::now()` is the true last clock read (PR #450 Codex review: sampling it before the other
  synchronous gates' lock reads let the read go stale before the key).
- **Drop, not defer.** The `use_current` slot decision stays frozen at `request_received_at`
  (Symptom-B protection); an over-cap frame at key time is dropped through the existing
  final-gate unwind (`tx.policy` Info diagnostic, strip clear, `report_unaired_frame` per frame
  so PAN-75 keep-call accounting reverses exactly as for a stale-QSO drop) and the QSO engine's
  existing retry timers own the re-send. No new bus message types; TUI paths stay byte-identical.
- **D5 above still holds at the *wait* layer**: a request that was already a late start when the
  pre-PTT wait began keeps today's path through `ptt_wait_step` (`waited_from_before_target`
  gating and its test are unchanged). PAN-117 closes the gap one stage later, at the final gate,
  which bounds elapsed slot time unconditionally.
- **Coalesce coherence** (`adaptive_coalesce_cap_ms`): extension headroom now subtracts the
  mandatory base collection window (`coalesce_collect_window_ms`) in addition to the elapsed
  time and safety margin. Without this, the scheduler could deliberately stretch a slot-start
  request to base + (cap − margin) ms under pileup load and have the new key-time gate drop it —
  a self-inflicted TX outage. Under the 3000 ms default a slot-start FT8 request's maximum
  extension drops 2500 → 1700 ms; the reclaimed time is decode margin on the air. The headroom
  is measured against the slot the head resolves to even when that slot is DEFERRED (PR #450
  Codex review): a head arriving at :14.5 for the :15 slot gets 3000 + 500 − 800 − 500 = 2200 ms
  of extension, not the full 3000 ms ceiling that would carry it to :18.3 and into the
  key-time drop. A deferred slot a whole cycle away still gets the ceiling.
- **Queue-time acceptance reserves the overhead too** (PR #450 review round): the first cut
  enforced the cap only at key time, so an FT8 request arriving 2.2–3.0 s into its slot (FT4
  1.1–1.5 s) passed the queue-time `mstr <= cap` check, sat through the unconditional 800 ms
  base coalesce wait, and was then ALWAYS dropped at the gate — scheduled, dropped, never
  deferred. Requests that took the base wait (every single `TransmitRequest`, and bundles
  coalesced from one) now decide `use_current` against
  `current_slot_acceptance_cap_ms` = effective cap − base window − safety margin (1700 ms at
  the FT8 3000 ms default), so such a request defers 30 s instead; `adaptive_coalesce_cap_ms`'s
  probe uses the same value so its deferred branch matches the decision the worker actually
  makes. A `MultiTransmitRequest` dequeued directly (autonomous bundle, mid-TX supersede
  re-enqueue) never takes the base wait, so the multi-TX arm reserves only the safety margin
  for it (`multi_tx_acceptance_cap_ms`: 2500 ms FT8, 1000 ms FT4 at the default) instead of
  deferring a bundle that can still key before the raw cap (review round 2). The key-time gate
  keeps the raw effective cap as its unconditional backstop, and single-TX mid-TX re-keys
  (which re-read the clock at the decision, with no coalesce wait in between) keep the raw cap.

## Keying without waiting on the bus channel table (PAN-202, 2026-10-21)

Deferred from PR #450 (Codex P2 thread `PRRT_kwDORcJovs6s0SAh`). Every PTT-on went through a
`MessageBus` method whose first step was `self.channels.read().await` on the `tokio::sync::RwLock`
covering the whole channel table. That ran after the TX worker's synchronous final gates (PAN-148
liveness/DX parity, PAN-115 hard mute, PAN-118 band plan, PAN-117 key time) had already said "in
time", and nothing re-checked them afterwards. A channel registration (`create_channel`, the
table's only writer) holding the write lock at that instant delayed the key-down for the whole
hold: a repro against the real `send_message_if` enqueued 151.3 ms after the simulated gate under
a 150 ms writer hold, 101 ms past a 50 ms cap. The lock is fair, so a queued writer also stalls
every later reader, and each `.await` on it is a cooperative-scheduling yield point.

- **Mechanism.** `create_channel(ComponentId::Hamlib)` publishes Hamlib's channel handle
  (`ChannelTx`: sender plus the entry's own message/error counters) into a private
  `rig_route: Arc<OnceLock<_>>`, inside the same write-lock critical section that inserts the
  table entry. `MessageBus::send_rig_command_if(message, authorize) -> SendIfOutcome` is a plain
  `fn`: expiry check, `sent_at` stamp, the PAN-134 `authorize` predicate, then a crossbeam
  `try_send` on that route, with no lock and no await. Counters and logs match the table path
  (both call the shared `try_send_on`). A message not addressed to Hamlib is `Dropped` with an
  `error!`; an unregistered Hamlib (replay mode, no-`pancetta-hamlib` builds) is `Dropped` with
  the same "No channel found" warning as before.
- **One key-down path.** `tx::send_ptt_command(bus, source, state, authorize)` builds the
  `SetPtt` and calls `send_rig_command_if`. Single TX, multi-TX bundles, tune and the TUI's
  manual `TogglePtt` all use it, so the fix holds after every final gate instead of per gate.
  The compiler enforces "no await between the last gate and the enqueue" at each site because
  the helper is synchronous.
- **Alternatives rejected.** A TX-worker-held cached `Sender` depends on startup order (Hamlib
  is absent in replay and no-Hamlib builds), would not cover the TUI relay task, must be
  re-acquired on restart, and contradicts PAN-134's no-raw-`Sender` rule. A synchronous method
  over the existing table (`std`/`parking_lot` lock, `blocking_read`, `try_read`) still waits
  for the writer's hold, panics inside the runtime, or drops key-downs during a registration. A
  lock-free copy-on-write table for every send changes ~210 send sites, adds a dependency and
  breaks PAN-134's contention tests.
- **Insert-once coupling.** Table entries are inserted once (a duplicate `create_channel`
  errors; supervised restarts re-register through `get_or_create_channel`, which returns the
  existing entry) and never removed or replaced, so the route is always the channel the table
  holds. Any future removal or replacement of a channel must update `rig_route` in the same
  critical section; `create_channel`'s doc comment says so and
  `pan202_rig_route_is_the_registered_channel` pins it.
- **Scope.** Only PTT commands use the route. PTT-off from `PttGuard` keeps its PAN-135
  confirmed-enqueue path (`send_message_retrying`); since PAN-273 that path is every TX-worker
  unkey (Step 9, multi-TX, tune, clock-step hold guard, supersede), not only the
  remote-revocation ones. Audio output keeps `send_message_if`
  (PAN-134's audio recheck), and every other send stays on the table path. The TUI's
  `TogglePtt` builds one message for either state, so its PTT-off takes the helper too, with the
  same best-effort semantics as its old `send_message`.
- **Tests.** `message_bus.rs` holds the table's write lock and asserts the rig route enqueues
  inside the hold within a 50 ms cap, with a hazard pin showing the table path still waits.
  `key_down_worker_tests` parks the real TX worker between its last gate and the
  key-down with a `#[cfg(test)]` `KeyDownProbe`, holds the table (`hold_channel_table`), and
  requires PTT-on on Hamlib's receiver within 500 ms for single TX, bundle and tune; the TUI
  helper is tested directly.

## A dropped key-down settles the frame as not sent (PAN-278, 2026-11-08)

When `send_ptt_command` came back `SendIfOutcome::Dropped`, the TX worker logged "PTT ON failed"
and carried on: it slept to the slot, enqueued the audio, and reported `success =
audio_enqueued`. With Hamlib's channel full or disconnected, the QSO engine got `TxFrameSent`
and Autonomous got `TransmitComplete { success: true }` for a frame that never keyed the rig. A
tune in the same state played a tone with no carrier.

- **Guard on the route.** The new path runs only when `MessageBus::has_rig_route()` is true.
  Without a Hamlib route every PTT-on is `Dropped` by design (replay mode and
  no-`pancetta-hamlib` builds, see the PAN-202 mechanism bullet above) and the audio is meant to
  go out, so those modes keep the old proceed path with a reworded warning. Every drop that can
  happen while a rig exists (a full or disconnected Hamlib channel) takes the new path. The
  predicate is PAN-273's, copied byte for byte so either branch merges cleanly.
- **Unwind like a pre-PTT refusal.** Single TX and bundles mirror the `Denied` arm: store
  `last_ptt_off_ms`, clear `ptt_active`, `ptt_guard.disarm()`, clear this cycle's pivot
  tombstones, clear the queue status, and report through `report_unaired_frame` (per item for a
  bundle, with `unwind_bundle_pivots`/`take_bundle_replaced`). That honours the PAN-185 pivot
  ownership rule: with no pivot the frame sends the failed `TransmitComplete` and its
  `TxFrameNotSent`; with a pivot only the replaced frame's `TxFrameNotSent` goes out, so nothing
  settles twice. The tune unwinds the same flag and is abandoned; its `TxStatusGuard` clears the
  TX badge. The tune's check is `!= Enqueued`, so a receive-gain `Denied` with a route is
  abandoned too, worded `refused` instead of `dropped`.
- **No PTT-off.** The PTT-on never entered Hamlib's queue, so there is nothing to unkey;
  `disarm()` is for frames whose PTT-on was never enqueued.
- **No remote audit.** The `Denied` arm's `emit_disarm_interrupt_signals` is the remote-arm
  audit and relay; a bus drop is not an arm event. The drop raises a `tx.ptt` Warn diagnostic
  instead (`PTT-on dropped (rig not keyed): '<text>' not sent`, `... multi-TX bundle of <n> items
  not sent`, `Tune: PTT-on dropped (rig not keyed); tune abandoned`).
- **Gap closed (PAN-643).** Hamlib can still discard an enqueued PTT-on or fail it at the rig.
  The worker now reads the frame's `TxDriveAttempt` confirmation at completion; see the PAN-643
  section.
- **Tests.** `dropped_ptt_on_tests` fills Hamlib's channel and reads its backlog only
  after the outcome settles (draining earlier lets the key-down through and hides the defect).
  It covers single TX, a two-item bundle, a tune, and the no-route proceed path on
  `worker_harness_without_rig`.

## An unconfirmed key-down settles the frame as not sent (PAN-643, 2026-12-25)

PAN-278 closed the bus-drop case, but an enqueued key-down could still fail at the rig owner.
Hamlib's command loop discards a key-down before data mode is ready, during a receive-gain
transition, while the restart inhibit is active, and when `hardware_ptt_on` refuses; a CAT error
on `set_ptt(On)` only logged. The worker still reported `success = audio_enqueued`, so the QSO
engine got `TxFrameSent`, Autonomous got `TransmitComplete { success: true }`, and retry and
stall counters, the keep-calling bound and a closing 73's log entry all counted a frame that
never aired.

- **Check at completion.** The key-down goes out `ptt_lead_ms` (80 ms by default) before the
  audio, too short to wait for a CAT answer, and a Step 7 check would change what airs. The
  worker reads the confirmation about 12.7 s later, after playback, so only bookkeeping changes.
- **Predicate.** `key_down_unconfirmed = audio_enqueued && message_bus.has_rig_route() &&
  !drive_attempt.key_down_confirmed()`, and `success = audio_enqueued && !key_down_unconfirmed`.
  `TxDriveAttempt::key_down_confirmed()` reads the flag the Hamlib loop sets through `confirm()`
  only when `set_ptt(On)` returns `Ok`. The check takes no lock and no await, so Step 9's
  PTT-off is not delayed and still goes through `PttGuard::release` (I12). Drive training stays
  skipped for an unconfirmed frame, because it is gated on `success`. A frame whose audio never
  enqueued keeps its PAN-182 report and gets no warning.
- **Settle as itself, then roll back the replaced frame.** `report_unconfirmed_frame` settles
  the frame with its own text and attempt (`AutonomousOutcome::Report`), then rolls back the
  frame a Step 4c pivot replaced through `report_pivot_duplicate_dropped` (Autonomous withheld).
  This is not PAN-278's pivot-aware `report_unaired_frame`: by completion the Step 6 and Step 8
  sleeps have already dropped the producing request as a pivot duplicate, so that report would
  leave the QSO with no outcome and the pivoted frame's attempt neither sent nor rolled back. The
  worker removes the tombstone and the `pivoted_from` entry first (`pivoted_this_key.take()`,
  `unwind_bundle_pivots` for bundles), so a retry with the same text and offset is not eaten at
  Step 0-dup. Bundles go through `report_unconfirmed_bundle`, per item with
  `take_bundle_replaced`.
- **Warning.** One `tx.ptt` Warn per transmission, as a log line and a Diagnostics event:
  `rig never confirmed transmit: '<text>' not sent`, or `rig never confirmed transmit: multi-TX
  bundle of <n> items not sent`. No remote-arm audit signal, as in the PAN-278 drop arms.
- **Logs not retracted.** The TX log, ALL.TXT and the Band Activity line record audio handed to
  playback, written when the audio starts (`logging-uploads.md` D10 and D11; I47 forbids other
  writers). The `tx.ptt` warning marks such a line.
- **Routes.** `has_rig_route()` is the only gate. `--replay` has no route and keeps the
  audio-only verdict. The default rig-control-off session and `PANCETTA_MOCK_RIG` do have a
  route; they are unchanged because `MockRig` confirms its key-downs.
- **Fixture switch.** Worker fixtures that hand Hamlib's receiver to the test never execute a
  key-down, so they would now see every frame unconfirmed. `MessageBus::test_confirm_key_downs`
  (compiled only under `cfg(any(test, feature = "test-harness"))`, false by default) makes
  `send_ptt_command_with_attempt` confirm an `Enqueued` key-down itself. Both worker harness
  builders set it; a test that needs an unconfirmed key-down clears it. A `Dropped` or `Denied`
  key-down stays unconfirmed, so the PAN-278 tests are unaffected, and the seam adds no lock or
  await to the key-down path (I10). Real-loop tests never set it.
- **Accepted risks.** A lost CAT reply can mean the rig keyed; the frame is then reported not
  sent and repeated once, which is the safe direction. A Hamlib loop still wedged when the frame
  ends reports it unconfirmed, and its queued key-down would key after the audio; PAN-634 and
  the PTT watchdog cover that existing behaviour. Nothing here ran on hardware.
- **Tests.** `hamlib/tests/key_down_confirmation_tests.rs` pins the confirmation contract on
  the real Hamlib loop (`Ok` confirms; CAT error, data mode, receive-gain transition, restart
  inhibit and hardware gate do not) and runs a CAT-error frame and a confirmed frame through the
  real worker. `tx/tests/unconfirmed_key_down_tests.rs` covers a self-CQ, a two-item bundle and
  the no-route path; `worker_gate_tests.rs`
  `pan643_unconfirmed_pivoted_frame_settles_once_and_clears_its_tombstone` covers the pivot; and
  `coord_sim.rs` `unconfirmed_closing_73_is_not_logged_and_reopens` covers a closing 73 through
  the QSO engine.

## A wait that drops a pivot's producing request settles it (PAN-649, 2026-12-29)

A Step 4c pivot (Step 4b per bundle item) swaps the frame for the freshest queued intent while
the request that produced that intent is still in the worker's inbox. The Step 6 and Step 8
waits drain the inbox, and they dropped that request as a pivot duplicate with no report. It
never reached Step 0-dup, the only place that cleared the tombstone and rolled back the replaced
frame. An aired pivot therefore never rolled back the frame it replaced, a refused pivot's
PAN-185 report assumed the producing request was still queued and would report for itself, and
the stale tombstone later dropped a legitimate re-send. What airs does not change; only reports
change.

- **Probe evidence.** Scratch tests on the unmodified worker used QSO `q`, a 1500 Hz request
  with attempt 11, a mirrored 1550 Hz intent with attempt 22, and the producing request sent
  while the frame was held at the PTT gate. The aired pivot reported success and `TxFrameSent`
  for attempt 22, but attempt 11 was never rolled back. A later re-send at 1550 Hz with attempt
  33 never keyed: it was dropped as `already sent via pivot`, attempt 33 was never settled, and
  attempt 11's rollback arrived only then. A remote frame refused at Step 7 (`Denied`) or by a
  pre-slot disarm told Autonomous nothing and left attempt 22 unsettled. A frame whose audio
  never enqueued, or that F8 aborted before its slot, settled attempt 22 but never rolled back
  attempt 11, and kept the tombstone. A two-item bundle (`qa` 1500 to 1550 Hz, `qb` 2200 to
  2250 Hz) aired and reported both items but rolled back neither replaced frame, whether the
  producers came as two `TransmitRequest`s or as one `MultiTransmitRequest`.
- **Absorb like Step 0-dup.** In the wait's `IncomingDuringTx::Drop` arm, a dropped
  `TransmitRequest` that `is_pivot_duplicate` matches goes through `absorb_pivot_duplicate`
  (`supersede.rs`). It removes the tombstone and moves the `pivoted_from` entry into the
  worker-local `PivotAbsorbed` list. Autonomous stays silent, because the pivoted frame owns the
  outcome. The wait now takes `WaitPivots` (`&mut` tombstones, replaced frames and absorbed list)
  in place of the read-only tombstone map. Requeueing the producing request so that Step 0-dup
  sees it later was rejected: it contradicts the ticket's premise that the wait dropped the
  request, a refusal that clears the tombstone would then re-key the same frame a slot later,
  and every aired pivot would gain an `already sent via pivot` Info diagnostic.
- **Flush at the next pass.** `report_absorbed_pivot_rollbacks` (`report.rs`) drains
  `PivotAbsorbed` through `report_pivot_duplicate_dropped`, so each rollback is durable (I30)
  and withholds Autonomous. It runs at the top of each `'worker` iteration, after
  `abort_current_tx` is cleared and before the non-blocking `inbox.try_recv()`, and at the top
  of each `'key_and_send` pass, before Step 1. It does not run in or right after the wait. The
  wait's poll stays synchronous so that no await delays a disarm's unkey through
  `PttGuard::release` (I12); a `Completed` Step 6 is followed by the timing-critical Step 7
  audio, and a `Completed` Step 8 by Step 9's unkey. Every exit of a frame returns to one of the
  two loop tops, so the rollback follows the frame's own report, the order Step 0-dup produced.
  The `'key_and_send` flush sends a supersede re-key's rollback before the re-keyed frame waits
  for its slot, well inside the QSO engine's four-slot retention of unsent attempts.
- **No refusal site changed.** Once the wait has moved the `pivoted_from` entry out, every
  `pivoted_this_key.take()` and `unwind_bundle_pivots` returns `None` for that key, so
  `report_unaired_frame(.., None)` settles the pivoted frame as itself with
  `AutonomousOutcome::Report`, Autonomous told. That covers Step 7 `Denied`, the pre-slot
  disarm and the post-Step-6 clock-step drop. The F8, playback-disarm and PAN-182 paths already
  report the frame's own failure, and the flush adds the missing rollback. The PAN-643
  unconfirmed path now finds no replaced frame and settles the frame, and the flush then rolls
  back the replaced frame, so its message sequence is unchanged.
- **Absorption rule.** Only a `Drop`ped `TransmitRequest` that matches the tombstone is
  absorbed. An exact in-flight duplicate or an untracked duplicate with no tombstone match is
  dropped as before. A tombstone match under a different authorization is not a `Drop` (it
  falls through to `Supersede` or `Requeue`), so it keeps its tombstone.
  `classify_incoming_during_tx` and `IncomingDuringTx` are unchanged. A remote frame whose arm
  is already stale aborts before the wait's first poll, so the producing request stays queued,
  the tombstone and `pivoted_from` entry stay, and PAN-185's pivot-aware report still applies,
  as it does for any refusal before a wait polled the inbox.
- **Bundle strip path.** `strip_already_sent_items` removes a requeued bundle's items that are
  identical to an in-flight item. Such an item that also matches the tombstone is a producing
  item, so it is absorbed the same way. This mirrors the bundle-arm Step 0-dup, which already
  treats a tombstone-matching bundle item as a pivot duplicate.
- **Ticket evidence corrected.** The ticket said the audio-not-enqueued (PAN-182) path used the
  PAN-185 pivot-aware report, so Autonomous heard nothing. The probe showed that path reports
  the frame's own failure; only the replaced rollback and the tombstone clear were missing. The
  fix is the same either way.
- **I45 checked from the base commit.** After a wait absorbed a pivot's producing request, this
  change alters what a Step 6 or Step 8 abort settles and reports, so I45 applies. A shutdown
  sends nothing new: it leaves the loop without the flush.
  `PANCETTA_BLESS_TX_ABORT=1 cargo test -p pancetta --lib coordinator::tx::abort_transcripts`,
  run in a worktree at the merge base `f83f244`, reproduced the committed
  `tx_abort_transcripts.golden` byte for byte (`git diff` empty). The branch then passes
  `abort_transcripts_match_golden` without the bless variable, so all 20 cells are unchanged and
  the committed golden stands. The cells take no pivot, so they do not reach the changed path.
  Of the abort outcomes after an absorption, `absorbed_pivot_tests.rs` pins only the pre-slot
  disarm and the pre-slot operator abort; no test drives a playback-phase abort or a supersede
  after one. Nothing here ran on hardware.
- **Tests.** `tx/tests/absorbed_pivot_tests.rs` drives the worker harness:
  `keyed_pivot_rolls_back_the_frame_it_replaced` (a later re-send at the pivoted text and
  offset keys and completes), `pivot_denied_at_audio_delivery_settles_both_attempts`,
  `pivot_disarmed_before_the_slot_settles_both_attempts`,
  `pivot_whose_audio_never_enqueues_settles_both_attempts`,
  `pivot_aborted_by_the_operator_before_the_slot_settles_both_attempts`,
  `keyed_bundle_pivot_rolls_back_each_replaced_frame` and
  `keyed_bundle_pivot_rolls_back_each_replaced_frame_when_one_bundle_produced_both`.
  `interruptible_sleep_tests.rs` pins the absorption rule:
  `wait_absorbs_a_pivot_duplicate_and_parks_its_replaced_frame`,
  `wait_absorbs_nothing_for_an_in_flight_duplicate_without_a_tombstone`,
  `wait_keeps_the_tombstone_for_a_differently_authorized_match`,
  `wait_absorbs_a_stripped_bundle_item_that_matches_the_tombstone` and
  `disarm_before_the_first_poll_leaves_the_producing_request_queued`.
  `report_transmit_complete_tests.rs` `absorbed_pivot_rollbacks_report_each_replaced_frame_once`
  covers the flush. The PAN-185 and PAN-643 pivot tests pass unchanged.

## A failed PTT-off keeps the PTT watchdog armed (PAN-272, 2026-11-10)

Hamlib's command loop cleared its PTT watchdog tracker (`ptt_on_since`) before it sent
`set_ptt(Off)`, and its `Err` arm only logged. When rigctld rejected the unkey, the watchdog had
nothing to act on, so the radio stayed keyed while every indicator said unkeyed.

- **Clear on `Ok` only.** The command loop clears the tracker after the rig acknowledges the
  unkey, never before the CAT call. A key-down still arms the tracker before the CAT call, so a
  key-down whose `set_ptt(On)` fails is still watched.
- **A failed unkey keeps the tracker.** The `Err` arm never writes `ptt_on_since`, so the
  original key-down time is kept. If the tracker is armed, it sets `ptt_unkey_failed` and
  latches `ptt_off_unconfirmed` through `latch_ptt_off_unconfirmed_unless_confirmed_since`,
  which raises the readiness strip's "⚠ PTT MAY STILL BE KEYED — check radio" blocker.
- **Latch only when armed.** A `None` tracker means no key-down was recorded, or the watchdog
  already confirmed an unkey while this one was failing. There is no evidence the rig is keyed,
  so a spurious unkey on a dead link raises no blocker. The `ptt_off_confirmations` snapshot
  taken before the CAT call lets a racing watchdog confirmation win, as in teardown.
- **A failed unkey is overdue.** The watchdog fires when `ptt_unkey_failed` is set, not only
  after the 14 s ceiling, so it retries the unkey on its next 1 s tick. Without this the retry
  waited for 14 s after key-down. `ptt_off_unconfirmed` is not reused as that signal: it is
  coordinator-wide, teardown also sets it, and it never clears on a mock rig.
- **One lock for both values.** `ptt_unkey_failed` is a separate flag instead of a new tracker
  type, so `ptt_on_since`'s readers (`swr_guard::poll_sees_keyed`, the PAN-252 refusal, the
  startup seed) are unchanged. It is read and written only under the `ptt_on_since` lock.
- **A watchdog PTT-off and a key-down are serialized.** The watchdog holds the `ptt_on_since`
  write lock from its eligibility check until its `set_ptt(Off)` returns, and clears the tracker
  and the flag under that same lock. A command-loop key-down takes the lock before
  `ptt_command_consumed` and releases it after its tracker update, before its `set_ptt(On)`. So
  a retry of a failed unkey either sees the key-down's fresh timer and cleared flag and stands
  down, or finishes before the key-down is sent; it cannot land after a superseding key-down from
  the same Hamlib generation's command loop and cut it off (PR #612 review). The real
  `RigctldClient` releases its connection mutex between retry attempts, so serializing at the
  client would not be enough. A retry also leaves `ptt_active` alone: the failed unkey was
  delivered, so its TX worker guard already cleared it, and a set flag belongs to the next
  transmission. Only an overdue (14 s) forced unkey clears it. Cost: a key-down that arrives
  while a watchdog PTT-off is in flight waits for that CAT call to return. Not covered: a
  watchdog retained in `hamlib_orphans` after a failed teardown uses its own generation's lock.
- **A new key-down supersedes a failed unkey.** Every accepted key-down swaps the flag off and,
  when it was set, restarts the timer. Otherwise the new transmission inherits the old, expired
  deadline and the watchdog cuts it within a second. Duplicate key-downs still cannot extend a
  live timer. Accepted trade-off: the backstop for the old transmission becomes the new one's
  unkey plus a fresh 14 s.
- **No TX gating change.** `tx_hard_mute_reason` and `tx_mute_causes` are unchanged; the latch
  stays display-only (PAN-89). A failed live unkey writes no Shift+D diagnostic; the strip item
  and the `error!` log are the signal.
- **Tests.** `pan272_ptt_off_watchdog_tests` drives the real command loop and watchdog with a
  `MockRig` whose `disconnect()` makes `set_ptt` fail. It covers the retry within one tick of the
  link returning, the fresh timer for a key-down after a failed unkey, no latch without a
  recorded key-down, and a confirmed unkey clearing the timer (a 16 s real-time wait). A
  `GatedOffRig` wrapper holds the watchdog's retry in flight while a new key-down arrives, and
  the test checks that the rig ends keyed.

## The watchdog's forced-off clears the keyed reservation (PAN-634, 2026-12-25)

Bit 1 of `MessageBus::gain_tx_gate` means "a key-down was enqueued and the rig has not
acknowledged a PTT-off since". Only the Hamlib command loop's acknowledged bus PTT-off cleared
it. The PTT safety watchdog's successful forced-off cleared `ptt_active`, its tracker and the
unkey latch, but not that bit. After a manual key-down hit the 14 s ceiling, or a rejected unkey
that the watchdog retried, `spot_call::rig_is_keyed` stayed true on an idle station, and band
hop, remote QSY, spot-call QSY, mode retune and the gain sweep stayed blocked until a later
transmission ended normally.

- **Clear bit 1 in the watchdog's `Ok` arm.** The watchdog captures a clone of `gain_tx_gate`
  and, after the rig acknowledges its forced PTT-off, runs `fetch_and(!2)`, the same call as the
  command loop's acknowledged PTT-off. Never a `store`: bit 0 (the receive-gain transition) and
  the enqueue counter (bits 2 and up) survive, so a key-down racing the watchdog keeps its
  reservation.
- **Inside the tracker lock.** The clear runs under the `ptt_on_since` write lock the watchdog
  already holds. A command-loop key-down takes that lock before it re-asserts bit 1, so a
  key-down queued behind the retry is admitted after the clear and sets the bit again.
- **No `unkey_failed` guard.** The clear runs on the overdue path and the retry path alike.
  `ptt_active` needs that guard because nothing re-asserts it; the next admitted key-down
  re-asserts bit 1, and the command loop's clear was unconditional too (until PAN-651).
- **Epoch and generation guards.** The watchdog reads `gain_tx_epoch` when it takes the tracker
  lock and clears only if no key-down was enqueued while its PTT-off was in flight. Without that,
  a key-down waiting on the lock lost bit 1 until the command loop admitted it, and a band hop,
  remote QSY or gain-sweep reservation could slip into that window (self-review). It also clears
  only while its generation is current: a watchdog orphaned in `hamlib_orphans` holds an older
  generation's lock, which does not serialize the current command loop. Both skips leave bit 1
  set, the pre-change safe direction. A key-down enqueued before the watchdog's tick but not yet
  taken by the command loop keeps the window `remote-operation.md` accepts for the command
  loop's clear. A TX worker key-down is not exposed, because its `PttGuard` sets `ptt_active`
  first.
- **Tests.** `hamlib/tests/watchdog_unkey_gate_tests.rs` drives the real command loop and
  watchdog with the PAN-272 mock-rig fixture. It covers a manual key-down forced off at 14 s,
  after which `execute_band_hop` 20 m to 15 m moves (and waits with `rig is keyed` before), a
  rejected unkey the watchdog retries, a gate that keeps bit 0 and one counter unit across the
  clear, and a manual key-down racing the retry that keeps its reservation.
- **Updated by PAN-635.** `hamlib::clear_keyed_level_after_forced_unkey` replaced the
  `fetch_and(!2)`; the epoch and generation guards stay. It also leaves the gate alone while a
  key-down is mid-enqueue (bits 2 and up), because that enqueue sets bit 1 before it bumps the
  epoch. The counter test now expects bit 1 to stay until the next acknowledged PTT-off. See
  `tui.md`, "The TX badge follows the keyed level".
- **Updated by PAN-651.** Neither the command loop's clear nor the watchdog's clears bit 1 while
  a key-down is queued behind the acknowledged PTT-off; the "unconditional" command-loop clear
  and the window it accepted are gone. See the PAN-651 section.
- **Not changed.** Hamlib teardown's fallback PTT-off, a new generation's startup PTT-off and
  key-downs the command loop discards still leave bit 1 set until the next acknowledged
  PTT-off. They over-report "keyed", the safe direction.

## An acknowledged PTT-off keeps the keyed level for a queued key-down (PAN-651, 2026-12-29)

The Hamlib command loop's acknowledged bus PTT-off ran `gain_tx_gate.fetch_and(!2)` even when a
key-down was already queued behind that PTT-off. The loop re-asserts bit 1 only when it admits
the key-down, so until then `spot_call::rig_is_keyed` read "not keyed". A spot-call QSY in that
window, up to one CAT round trip when the watchdog held the tracker lock, sent its `SetFrequency`
behind the key-down, and the retune reached a keyed rig. A `MockRig` test reproduced it: the
level read `gain_tx_gate=0` after the acknowledgement and the retune landed while keyed.

- **Gate the clear on `GainSafety::key_down_pending`.** `hamlib::clear_keyed_level_after_acknowledged_unkey`
  replaced the `fetch_and(!2)`. It clears bit 1 only when no admitted key-down is waiting for the
  command loop and none is mid-enqueue (bits 2 and up). `pending_on` counts consumption, so it
  has no capture-time race. The loop is serial, so a key-down still counted while it handles a
  PTT-off is queued behind it. The ticket's alternative, an epoch stamped on the PTT-off message,
  misses a key-down that slips ahead of the PTT-off in the queue and would leave bit 1 stuck on
  an idle rig; it would also touch every PTT-off producer and the `SetPtt` variant.
- **Checks inside the compare-and-swap, epoch read first.** The predicate runs inside the
  `fetch_update`. The helper reads `gain_tx_epoch` before the swap and re-sets bit 1 if it moved,
  which covers a key-down whose whole enqueue ran between the checks and the swap and left the
  gate word unchanged. Re-setting on the epoch, not on `pending_on`, never sets bit 1 for a
  key-down that failed to enqueue.
- **No `ptt_sync_gate` in the command loop.** The PTT-off arm runs on every frame. Band hop and
  receive-gain recovery and reserve treat a held gate as busy, so even a `try_lock` on every
  acknowledgement would make them back off, and a blocking lock would stall the only CAT consumer.
  The watchdog keeps its existing `try_lock`, since it runs rarely.
- **The watchdog's clear uses the same predicate.** `clear_keyed_level_after_forced_unkey` also
  skips the clear while a key-down is pending. That covers a key-down enqueued before the
  watchdog read the epoch and still waiting on the tracker lock it holds, the window PAN-634 and
  PAN-635 left open. The epoch test and the generation guard stay.
- **A widened over-report.** A key-down queued behind an acknowledged PTT-off and then discarded
  by the loop (data mode not ready, receive-gain transition, restart inhibit, hardware PTT
  refusal), or drained by a Hamlib restart or the shutdown drain, leaves bit 1 set until the next
  acknowledged PTT-off. So does a pending key-down that kept the watchdog's clear from running
  and was then discarded. Before this change the race had already cleared it. This is the safe direction `tui.md` documents: the TX worker follows its
  key-down with a PTT-off, and `p` sends PTT-off while the level reads keyed.
- **Known limit.** Between a successful swap and the epoch re-set, the level reads "not keyed"
  for a few instructions. Reaching that needs a whole gated key-down enqueue inside the loop's
  `fetch_update` and a gated reader taking `ptt_sync_gate` inside that instant. The watchdog's
  helper has the same shape of gap.
- **Not changed.** The key-down arm's re-assert stays as a backstop for the gain-sweep restore's
  `store(0)`, and its bit-0 check still discards a key-down a receive-gain transition overtook.
  Station-agent `remote_qsy_refusal` still reads the level without `ptt_sync_gate`.
- **Tests.** `hamlib/tests/queued_key_down_clear_tests.rs` drives the real command loop,
  watchdog and `handle_spot_call` with a `MockRig` wrapper that holds PTT-offs in flight. It
  queues a key-down behind an acknowledged PTT-off and checks that the spot call parks with
  `Queued: QSY to 15M 21.074 MHz after this frame, then call ZL1ABC`, no retune lands while
  keyed, and the call retunes once after the next PTT-off. Unit tests pin the helper: it clears
  only with nothing pending, never drops bit 1 while a key-down is pending (a watcher thread over
  500,000 calls), and restores bit 1 for an enqueue inside the swap. `manual_ptt_level_tests.rs`
  `forced_unkey_keeps_the_level_while_a_key_down_waits_for_the_command_loop` pins the watchdog's
  new skip.

## High SWR halts the station (PAN-251), 2026-11-01

`[rig.power_control.protection] swr_protection` (default on) and `max_swr` (default 3.0) were
read by nothing. `RigctldClient::get_swr` turned an unparseable reply into `Ok(1.0)`, and the
mock rig could not report above 3.0:1, so a rig with a bad antenna looked protected and was not.
The guard lives in `pancetta/src/coordinator/swr_guard.rs`; the halt it shares with Shift+Q is
`pancetta/src/coordinator/tx_halt.rs`.

- **Gate on `swr_protection` alone.** `[rig.power_control].enabled` defaults to false and means
  "set rig power". Gating on it would leave the default-on protection off.
- **Trip on one valid reading strictly above `max_swr`.** A valid reading is finite and at least
  1.0. `0.0`, which Hamlib may report with no RF, is "no reading", never "perfect"; anything
  below 1.0 is ignored the same way. One reading is enough (`SWR_TRIP_CONSECUTIVE_READINGS = 1`),
  as the ticket's scenario reads. Whether key-down transients need two is a question for the
  real-rig step, which can raise the constant without a redesign.
- **Keyed means `ptt_active || ptt_on_since.is_some()`.** `ptt_active` is the TX worker's
  `PttGuard` (single, bundle, tune). `ptt_on_since` is the Hamlib loop's record of any accepted
  `SetPtt(true)`, so manual PTT counts. Before this change manual PTT got no SWR samples at all.
- **A trip is the Shift+Q halt plus an explicit PTT-off.** `TxHaltHandles::halt()` is
  synchronous and stores abort, autonomous off and `TxPolicy::Disabled` with no await in
  between. `cancel_all_qsos()` sends `CancelAllQsos` through `send_message_durable`, so a full
  QSO channel parks it instead of dropping it; Shift+Q now gets that durability too. The trip
  also enqueues `send_ptt_command(.., false, || true)`, so a manual-PTT carrier and a stuck
  worker unkey, and on every later keyed tick before unkey it re-asserts abort and PTT-off. The
  14 s PTT watchdog stays the last backstop.
- **The latch lives in `TxPolicy`, not in a health mute.** The PAN-5 restart window and the
  PAN-115 CAT-link and audio-output mutes clear on their own because the fault can be seen
  clearing while receiving. SWR can only be read under forward power, so a self-clearing gate
  could never see the fault clear without keying into it. The trip latches until a person
  acts: `g` re-enables TX after the antenna is fixed and `a` resumes autonomous. Headless
  stations stay RX-only until restart, because both are TUI keys.
- **Unavailable is warned about, never blocked.** On a real CAT rig with protection on, the
  first connected poll tick calls `reports_swr()` (rigctld `+\dump_caps`, `Get level:` contains
  `SWR`) with a 3 s timeout (`SWR_PROBE_TIMEOUT`). `Ok(false)` is Unsupported and alerts at once:
  `SWR protection is unavailable on this rig (it does not report SWR over CAT)`. An error or
  timeout is Unknown and is not alerted at startup, so a rigctld without the `+` protocol never
  raises a false alarm. The runtime check covers that case: a keyed period of at least
  `SWR_UNAVAILABLE_MIN_ATTEMPTS = 4` poll ticks (500 ms each) with no valid reading alerts once:
  `SWR protection is unavailable on this rig (no SWR reading during the last transmission)`.
  Both alerts share one latch per Hamlib session, and a valid reading re-arms it. With rig
  control off (mock rig) there are no availability alerts, because the strip already says
  `rig: no CAT`. The trip itself acts on whatever rig is in use, the mock included.
- **The rig layer stops inventing readings.** `RigctldClient::get_swr` reads once through
  `send_command` (like `get_split`) and returns `Err` on an unparseable reply; `RigStatus.swr`
  from rigctld is `None`. `MockRig` with `simulate_swr: false` returns `Err(not_supported)` and
  `swr: None`, and `swr_override: Option<f32>` returns a fixed, unclamped reading. The poll loop
  already redials a dropped link, so dropping the old 3x retry loses nothing.
- **The threshold is validated at load.** With protection on, `max_swr` must be finite and
  above 1.0, or config validation fails with `Invalid configuration value:
  power_control.protection.max_swr = 0.5 (must be a number above 1.0 while swr_protection =
  true)`. The guard also replaces an invalid in-code value with 3.0 and logs a warning.
- **Only valid readings reach the status-bar chip**, so an `Ok(0.0)` no longer shows as
  `SWR 0.0:1`.
- **Alert strings are fixed.** The trip alert is `High SWR {swr:.2}:1 (limit {max_swr}:1): TX
  halted. Check the antenna, then press g to re-enable TX`, with a retained Shift+D entry under
  target `rig.swr`. The reading uses two decimals so 3.04 never shows as "3.0" next to a 3.0
  limit; the limit uses `f32` Display, so it shows as `3`.
- **Test seam.** One `#[cfg(test)]` coordinator field, `test_mock_rig`, which
  `start_hamlib_component` uses instead of `MockRig::default()` on the rig-disabled path.
  Production code paths do not change.
- **Alternatives rejected.** A new `TxMuteCause::HighSwr` with its own clear key: about 30
  `tx_hard_mute_reason`/`tx_mute_causes` sites across two crates plus `pancetta-tui`, for no
  behavior the ticket asks for. Gating on `power_control.enabled`: leaves the default-on
  protection off. A per-frame abort: the QSO engine re-keys the same frame next slot. Blocking
  TX on a rig that cannot report SWR: the ticket asks for a warning, not a block, and TX on
  such a rig behaves as it did before. Keeping the 3x retry in `get_swr`: the coordinator
  already samples every 500 ms while keyed and the poll loop redials a dropped link, so the
  retry only added warnings.

## What the configured PTT method actually controls (PAN-121, 2026-11-01)

An audit, not a behavior change. `[rig.ptt].method` is `pancetta_config::rig::PttMethod`
(`pancetta-config/src/rig.rs:274`): None, Cat, Serial, Parallel, Usb, SoundCard, Vox and Network.
There is no `Cm108` variant and no CM108-specific runtime method. `Usb` is not evidence of CM108
support. The separate `pancetta_ft8::transmit::PttMethod` enum is not fed by this setting.

- **Configuration and picker.** `pancetta setup` asks for it (`setup_ptt`,
  `pancetta/src/main.rs:2678`), rig bookmarks store it (`RigBookmark::ptt_method`,
  `pancetta-config/src/rig.rs:76`), and the setup summary and `test-rig` header print it. The rig
  picker offers None, Cat, Serial and Vox (`pancetta-tui/src/app.rs:909`). The relay stores the choice in the live config
  (`pancetta/src/coordinator/tui_relay.rs:2846`), and `Config::set_rig_in_file`
  (`pancetta-config/src/lib.rs:809`) writes it to the config file.
- **Normal runtime PTT is CAT through rigctld whatever the method says.** Every `SetPtt` reaches
  `rig.set_ptt` in the Hamlib task (`pancetta/src/coordinator/hamlib.rs:2752`, `:2805`), and
  `pancetta-hamlib/src/rigctld.rs:805` sends `T 1` or `T 0`. No code on that path reads the method.
- **Managed rigctld gets no PTT selection.** The spawn at `pancetta/src/coordinator/hamlib.rs:1580`
  passes model, port, baud rate and listen address only. An externally configured rigctld may still
  drive serial, CM108 or other hardware PTT on its own, independent of Pancetta's setting. That is
  rigctld's configuration, not Pancetta's.
- **The diagnostic exception.** `pancetta test-rig --ptt` does branch on the method
  (`pancetta/src/main.rs:3065`): Serial pulses RTS for one second, Vox prints guidance, Cat reports
  that its test is not implemented, and None skips. So the setting is not wholly cosmetic across
  the executable, but it never selects how a real transmission is keyed.

Removing the unused variants, or wiring Serial/Vox/hardware PTT into the runtime path, is separate
work that needs hardware validation. Existing config values, picker choices and runtime behavior
stay as they are. Nothing here was checked against a physical rig or on the air.
(Serial and CM108 landed in PAN-357 and PAN-476; VOX landed in PAN-618, below.)

Superseded for runtime keying by PAN-357 below.

## The PTT method selects the keying path (PAN-357, 2026-11-22)

Before this change `[rig.ptt].method` never chose how a transmission keyed (PAN-121 above). Every
key-down ended at `RigctldClient::set_ptt` (`T 1`/`T 0`), and validation accepted every value, so
`vox` or `serial` keyed through CAT without saying so. Now validation refuses every method with no
keying path (`PttConfig::refusal`, `pancetta-config/src/rig.rs`), and `serial_rts` keys the RTS
line of a separate serial port (`pancetta/src/coordinator/ptt_line.rs`). `pancetta test-rig --ptt`
opens `rig.ptt.device` for `serial_rts` and refuses `serial` as untestable.

- **Refuse only while rig control is on.** With `[rig.interface] enabled = false`, PTT goes to the
  mock rig and keys nothing, so no method keys silently there. Refusing would reject decode-only
  stations.
- **`none` still keys through rigctld.** It is the default and keyed by CAT before. Making it
  "never key" would stop TX on working stations, so only its labels and docs changed.
- **`SerialRts` is `serial_rts`, with the alias `serial-rts`.** The schema is snake_case. The alias
  makes the ticket's spelling parse, and a save writes `serial_rts`.
- **The refused variants stay in the enum.** They must parse so validation can name the value.
  Removing them would turn the refusal back into serde's `unknown variant`.
- **`serial_rts` needs a separate `rig.ptt.device`, with no fallback to the CAT port.** rigctld
  owns that port, pancetta's exclusive open would block a managed rigctld respawn, and two
  programs would drive one line. Validation compares trimmed strings. `PttLine::configure` also
  refuses a device that canonicalizes to the CAT port, which catches `/dev/serial/by-id` symlinks.
  There is no path-shape check, because by-id paths are the recommended Linux form.
  Superseded by PAN-476 below for a device that is or resolves to the CAT port: managed
  rigctld keys that port's RTS line instead.
- **`polarity = "negative"` is refused for `serial_rts`.** Linux lowers RTS when the port closes
  (HUPCL) or the process exits, so an inverted line would key the rig whenever pancetta is not
  running.
- **Under `serial_rts` only the line keys, never `T 1`/`T 0`.** No scenario asks for both, sending
  both could double-key, and a failed `T 0` would make a confirmed line drop look like a failed
  unkey.
- **The wrapper sits below `RigControl`.** `start_hamlib_component` wraps the rig it built in
  `ptt_line::LineKeyedRig`, so all six Hamlib `set_ptt` sites and every producer (TX worker,
  bundles, tune, manual PTT, SWR halt, autonomous halt) drive the line. `PttGuard`,
  `send_ptt_command`, the `SetPtt` arm, the PAN-322 abort golden and the PAN-272/273/277/278
  invariants are unchanged. `get_ptt` reports On while the line may be asserted, and every other
  `RigControl` method forwards to the inner rig. Hamlib's `-P RTS` was rejected: it cannot cover
  an external rigctld, and pancetta cannot test it without a fake daemon that records argv.
- **A managed data mode keeps its keyed guard.** With `rig.data_mode` set, `RigctldClient`
  refuses a mode or VFO change while it knows the rig is keyed, but under serial RTS it never
  sees the key-down. So the wrapper refuses a key-down while the data mode is not ready, refuses
  `set_frequency`, `set_vfo`, `set_memory_channel`, `set_split` and `set_split_freq` while the
  line may be asserted, and drops the line before a (re)connect prepares the mode, as the
  client's own connect sends `T 0` first. A key-down and those calls are serialized. Without a
  data mode they forward unchanged.
- **One `PttLine` per coordinator, opened once and held for the session.** Reopening per frame
  would pulse RTS on Linux at every open, and a per-generation handle would hit `EBUSY` on restart
  while the old `Arc` is alive. `configure` reconciles it at each Hamlib start: it reuses an open
  handle for the same device, and lowers and closes the old one when the target changes or goes
  away. Shutdown lowers and latches it directly, concurrently with the Hamlib drain and
  independent of the Hamlib loop.
- **Blocking serial calls run on `spawn_blocking`.** USB-serial modem-line ioctls can block, and
  `block_in_place` panics on the current_thread runtimes the Hamlib tests use.
- **A poisoned line lock refuses key-down and lets unkey proceed** with the recovered state. TX
  fails closed and an unkey is never blocked.
- **No new TX hard-mute cause for an unopened line.** A refused key-down already plays audio
  unkeyed for CAT (the `SetPtt` arm only logs it), and a mute cause would touch the PAN-89 parity
  test, the readiness strip and every `tx_hard_mute_reason` caller. A failed open is reported at
  Hamlib start as a rig error (`Serial PTT: cannot open serial PTT port …`), and each key-down
  retries it.
- **CM108, DTR and RTS on the CAT port are refused, tracked in PAN-476.** CM108 needs a HID path,
  DTR glitches at open on Linux, and both fit rigctld's `-P` better. Superseded by PAN-476 below.
- **The picker and the wizard offer None, CAT and Serial RTS.** The relay checks the candidate PTT
  settings before writing, so `serial_rts` without a device is refused with `Rig not applied:
  <reason>`, and an operator with a device set can switch live. The wizard prompts for the device
  and keeps the previous method when a choice breaks a rule.
- **One PR.** With validation alone, `serial_rts` would validate but still key by CAT, so the
  schema and the keying path ship together.

Line level at open. Linux raises DTR and RTS when a tty opens with a nonzero baud rate, even with
`dtr_on_open(false)`, so `open_serial_rts_port` writes RTS low immediately after the open. That
can still leave a brief pulse at open, which is one reason the port is opened once per session.
On Windows, `FlowControl::None` sets `RtsControl::Disable`, so the port opens with RTS low. On
Linux, HUPCL lowers RTS when the port closes or the process exits, including after `kill -9`.
These statements come from reading serialport 4.10.1 and Linux tty behavior, not from a device. A
pty has no modem lines, so tests drive a fake line through `PttLine::with_opener`. Hardware
qualification is pending.

## Managed rigctld keys CM108, DTR and single-port RTS (PAN-476, 2026-12-05)

PAN-357 refused CM108, DTR and RTS on the CAT port. Now `rig.ptt.method = "cm108"`,
`"serial_dtr"` (alias `serial-dtr`) and `"serial_rts"` whose device is or resolves to the CAT port
key through the rigctld pancetta spawns, started with `-P CM108|DTR|RTS -p <device>`. The rig
stays a plain `RigctldClient`, so its existing `T 1`/`T 0` keys the line. `ptt_line::ptt_route`
(`pancetta/src/coordinator/ptt_line.rs`) is the one mapping from `rig.ptt` to a keying path. It
returns `Cat`, `Line` (PAN-357's pancetta-owned RTS line), `Rigctld` or `Refused`.

1. **Key the three new cases through managed rigctld's `-P`/`-p`.** `RigctldClient` already sends
   `T 1`/`T 0`, so `PttGuard`, the `SetPtt` arm and the PAN-322 abort golden do not change. CM108
   needs no HID code in pancetta.
2. **`serial_rts` on a separate port keeps PAN-357's line.** It works with an external rigctld and
   drops RTS through HUPCL when pancetta dies. Exactly one path owns each line: `ptt_route` sends
   a shared or linked port to rigctld and a separate port to `PttLine`.
3. **DTR goes to rigctld too.** A pancetta-owned open pulses DTR on Linux as much as rigctld's
   does (serialport 4.10.1), so owning the line buys nothing against the open pulse.
4. **New variants `Cm108` (`cm108`) and `SerialDtr` (`serial_dtr`, alias `serial-dtr`).** Both
   need a non-blank device and refuse negative polarity, because rigctld has no inverted setting
   for DTR or CM108. `cm108` refuses the CAT port by trimmed string, since a `hidraw` node is not a
   serial port.
5. **`serial_rts` and `serial_dtr` accept the CAT port.** When the device equals the CAT port, or
   `resolves_to_cat_port` says it is a link to it, `-p` gets the CAT port string. Hamlib shares
   the CAT descriptor only when the two strings are equal.
6. **One route function, also applied at runtime.** `ptt_route` first applies
   `PttConfig::refusal` with rig control treated as on, so a config that skipped validation never
   keys. Only configs that already fail validation change behaviour: they are refused instead of
   keying by CAT.
7. **`RigctldPtt` has private fields.** Only `ptt_route` builds it, so `-P` is always `CM108`,
   `DTR` or `RTS`, never copied from config, and `-p` never appears without `-P`.
8. **Bind key-down permission to the running managed child (PAN-540).** At start, with a probe
   socket open, Hamlib checks that pancetta's managed child is alive and that its saved endpoint
   and PTT arguments match. The coordinator then gives `RigctldClient` an authority
   (`with_managed_ptt_authority`) that answers whether that same child is still running. Every
   connect asks it once, after its socket opens; only a connection that got yes can send a
   key-down, and every connection can send `T 0`. A child that is running when asked was running
   when the socket connected, and while it runs it holds the listener, so the socket reached it
   (assuming no port sharing, as the start check does). Key-down does not ask again: a TCP
   connection cannot move to another process, and if the child exits its socket closes. The
   authority holds an `Arc` of the checked child, so a later spawn never answers for an old
   client, and a poisoned lock answers no. A key-down is never redialled or replayed. History:
   PAN-476 first bound permission to the startup socket alone, so a failed startup `f` (radio off
   at start), a 1 s CAT command timeout or a gain-read `RPRT` lost key-down until restart.
   PAN-541 adds a bounded startup wait. rigctld binds its port only after `rig_open()`
   returns, so a slow rig open can outlast the 2 s settle. After the settle, Hamlib probes a
   freshly spawned child at once, then every 100 ms, for up to 8 s. A connect that starts before
   the deadline runs at most 1 s and ends by it. The last probe starts at the deadline with a
   250 ms connect timeout, so a listener that came up during the final pause is still found.
   Liveness is checked after every failed probe. A child that exits stops
   the wait and keeps the "failed to start or exited" refusal. A child still alive at the deadline
   is refused with `Managed rigctld was still not listening after 8 s at <endpoint>`. The 8 s
   budget is a judgment: it covers one fully retried slow-rig open. After a prompt teardown, a
   PAN-59 live switch that waits out the budget still answers inside the rig picker's 20 s timer.
   A slow teardown plus a late bind can pass that timer. A child that binds after the deadline
   stays refused until Hamlib restarts. The startup check assumes the probe reached
   the managed child and cannot distinguish a different listener at the same endpoint.
9. **The refusal lives in `RigctldClient`, not in a wrapper.** `with_ptt_refusal(Some(reason))`
   makes every key-down return the reason before any socket write. A wrapper would have to
   forward every `RigControl` method, as `LineKeyedRig` does. Unkeys still send `T 0`, so nothing
   blocks an unkey.
10. **No new TX hard-mute cause.** As in PAN-357, a refused key-down logs `Failed to set PTT`, and
    the Hamlib start reports the reason as a rig error. A mute cause would touch the PAN-89 parity
    test and every `tx_hard_mute_reason` caller.
11. **Hamlib checks the CAT port before reconciling `PttLine`.** A live switch from `serial_rts`
    to `serial_dtr` on the same port closes pancetta's handle before rigctld opens it. If lowering
    the old RTS line fails, Hamlib skips the spawn only when rigctld's `-r` or `-p`
    would open that unreleased device. It then starts rigctld through the reconnect
    path within one 5 s health tick after the line is confirmed low. Other routes
    start rigctld at once, while `LineKeyedRig` refuses key-downs until release.
12. **The DTR criterion covers what software can prove.** Tests show that pancetta opens no PTT
    device of its own, that startup sends only `T 0`, and that a key-down sends `T 1`. The open
    pulse itself is hardware-only.
13. **No CM108 pin option and no OS gate for `cm108`.** Hamlib keys GPIO3, which the common
    interfaces use. A field mapped to `--set-conf ptt_bitnum=N` can follow if an operator needs
    another pin. Hamlib's `cm108_open` opens the path on every OS. A failed open fails `rig_open`,
    so CAT polling fails and TX is already muted.
14. **No path-shape check on `-p`.** PAN-357 keeps by-id paths valid, and `device_path_looks_safe`
    rejects them. The value is one argv element with no shell. The CAT port, which `-p` repeats
    for a shared port, is still checked by `device_path_looks_safe`.
15. **`test-rig --ptt` keys rigctld-routed methods through the daemon it connects to.** It never
    spawns rigctld, so it says it cannot check that daemon's `-P`. The operator asks for the 1 s
    pulse explicitly.
16. **The picker and the wizard offer all five methods.** The relay checks the candidate with
    `refusal` before writing. The PAN-59 live switch kills the managed child, so the next start
    spawns it with the new `-P`.
17. **One PR.** Validation alone would let `cm108` validate while it still keyed by CAT.

Hamlib facts. These come from reading Hamlib `master` sources (`tests/rigctld.c`, `src/rig.c`,
`src/cm108.c`), not from running a daemon or checking the Hamlib version operators run. `-P`
matches its value case-sensitively with `strcmp`, and an unknown value exits 2. `-p` without `-P`
defaults to RTS. In `rig_open`, a PTT path equal to the CAT path by `strcmp` reuses the CAT
descriptor and drives only the PTT line low, so a shared port must pass the CAT port string to
`-p`. A separate DTR or RTS port is opened, driven low and closed again in `rig_open`. The first
key-down reopens it and holds it. So on Linux a separate DTR port pulses DTR once at rigctld start
and once at the first key-down, where the rig is being keyed anyway. CM108 keys GPIO3
(`DEFAULT_CM108_PTT_BITNUM 2`) on every OS.

Tests. In `pancetta/src/coordinator/ptt_line/tests/`, `ptt_route_tests.rs` covers the route, the
argv and the refusal decision, and `managed_rigctld_ptt_tests.rs` runs the real Hamlib start
against a stand-in `rigctld` script on `PATH` and a fake daemon.
`pancetta-hamlib/src/rigctld/tests/ptt_refusal_tests.rs` covers the client refusal. The DTR open pulse is hardware-only, and no automated test covers it.
Hardware qualification is pending.

## VOX keys on the TX audio (PAN-618, 2026-12-31)

`rig.ptt.method = "vox"` was a parsed value that validation refused while rig control was on, and that
the PAN-617 mute silenced while it was off, so an audio-keyed interface could not transmit on purpose.
Now `ptt_line::ptt_route` returns `PttRoute::AudioOnly` for VOX in both CAT states, before the rig-off
fallback, and validation accepts it with no `rig.ptt.device`.

The Hamlib start wraps its rig (the `RigctldClient`, or the mock rig with CAT off) in an audio-keyed
adapter that follows `LineKeyedRig`'s delegation. `set_ptt` On and Off are a logical TX reservation and
its release, acknowledged locally and never sent to the wrapped rig, so no `T 1` or `T 0` reaches
rigctld. Frequency, split, mode, meters and the connection generation forward unchanged. The bus
request and `PttGuard` still serialize admission, keep gain changes and retunes out of TX, and settle
releases, so I11, I12 and I14 keep their machinery; the audio flush is the stand-down. The adapter is
not built from `with_ptt_refusal`, which would mark every aired frame unconfirmed under I11 (PAN-643).

Two other paths could write `T 0`. A VOX `RigctldClient` replaces its forced connect-time unkey with a
read-only check that PTT is off, and fails closed if the rig reports On. Shutdown skips its direct
rigctld unkey once a VOX Hamlib generation is installed; with none installed, or a previous
hardware generation still in place, the direct unkey stays as the safety net. With CAT off the
adapter also reports no SWR metering, so I20 warns instead of trusting the mock's simulated SWR. A serial RTS line retained from the previous settings keeps its wrapper and its
cleanup: it refuses new TX until the line is confirmed low, then hands over to the adapter.

Halt. `TxHaltHandles::halt` (Shift+Q and the SWR trip) disables TX, then advances the output
generation on a VOX route. A worker that samples the new generation also reads the disabled policy.
Every live output ring follows the generation across open and reopen. The TX worker tags each play
with the generation it sampled when it took the request,
before the arm's final policy check. At the top of each output callback, after any pending flush,
the ring compares the generation its samples were admitted under with the halt generation. If a
halt moved past it, the callback discards the ring without marking it played and outputs a silent
buffer. So the first callback after the halt is silent even with the worker or the audio relay
paused; device audio already handed to the driver can finish. The worker's abort and PAN-642 flush
still run as before. A play tagged before the latest halt is never queued and settles as not
started, so re-enabling TX cannot revive the aborted waveform. A play tagged after it first flushes
the ring and arms its generation only once that flush is confirmed; an unconfirmed flush leaves the
ring silent and the play not started. Hardware routes keep their ordered worker flush on halt.
When Hamlib switches between hardware and audio keying, it advances the same generation to discard
the previous route's audio, even if the output device stays open. The radio's VOX hang time is
outside any bound Pancetta can give.

Operator surfaces: the setup wizard offers `VOX (the interface keys on audio)` as choice 6 with no
device prompt, the TUI Rig Config picker gains `VOX` after CM108, the idle `p` key refuses with
`Can't key PTT — this interface keys on audio (VOX)`, and `test-rig --ptt` reports
`PTT test: skipped (the interface keys on audio)` after the link and frequency steps. Experimental: no
VOX interface has been tested. VOX hang time, gain and threshold, and audio level are out of scope.

## Shutdown unkeys through the Hamlib loop (PAN-277, 2026-11-10)

The signal handler sets the shutdown flag before coordinator cleanup runs. The
Hamlib command loop therefore drains after that flag instead of exiting. It
executes only PTT-off through the normal SetPtt arm, discards all key-downs and
other commands without CAT I/O, and skips redundant unkeys after confirmation.
This preserves the existing confirmation and receive-gain bookkeeping.

The coordinator queues its own unkey, joins or aborts the TX worker, waits for
its pending PttGuard fallback to be queued, then sets hamlib_drain_stop. The loop
reads that stop before reading its queue, and exits only when empty. A 30 s
ceiling prevents an abandoned drain from running forever. The TX join and
fallback settle each get 1 s; Hamlib gets 10 s because a failing unkey on its
normal client took about 4 s in planning tests. Handles are selected by component,
since supervisor restarts can change their order.

A fresh direct rigctld client runs concurrently as an independent backstop. Its
6 s budget covers connection verification with f and T 0, with a 3000 ms command
timeout and 2000 ms TCP connect timeout. A rig taking 1.5 s per reply needs about
3 s. Raising only the outer budget fails because the default 1000 ms command
timeout rejects f. Replay and disabled-rig gates remain in force. Concurrent
attempts avoid adding the two budgets serially. Enqueue logs say queued, since
a bus send cannot prove the rig acted.

Reordering cleanup alone cannot help a loop that already exited. A fixed sleep
races with the producer. Restart teardown can take about 13 s and replays to the
same abandoned queue. The explicit producer-stop handshake avoids those paths.
Planning measured unkey 33 to 44 ms after the flag with the real TX worker and
a mock rig. Hardware and systemd qualification remain pending.

## One handler per TX-worker abort outcome (PAN-322, 2026-11-10)

The TX worker matched every abort outcome inline: 20 `SleepOutcome` arms across the four Step 6
and Step 8 sleep sites, 6 `PttWait` arms across the two Step 4 sites, and 8 late-cap computations.
PAN-322 moves each outcome into one handler. Behaviour and log lines do not change.

- **`SlotTimingContext`.** One request's slot and PTT timing: active protocol, raw
  `tx_late_max_ms`, `tx_self_parity`, `ptt_lead_ms`, sample rate, `slot_ns` and
  `request_received_at`. Each arm builds it at Step 2, where it used to load `slot_ns`, so a
  single-frame re-key pass rebuilds it. `late_cap_ms()` is the per-mode late cap and
  `ptt_target(target_slot)` is the slot start minus the PTT lead. The two supersede helpers take it
  plus `SupersedeInFlight`, `WorkingFrame` and `SupersedeIo`, which removed their
  `too_many_arguments` allows.
- **`on_sleep_outcome`** handles the Step 6 (pre-slot) and Step 8 (playback) `SleepOutcome` of both
  arms and returns `ControlFlow<SleepBreak>`. A helper cannot jump to a loop label, so each call
  site has a short `match` that turns `TxExit` into its own `break` or `continue`. A `Superseded`
  outcome goes back to the call site's existing supersede handling. The single-frame supersede
  bodies stay inline at the two single-frame sleep sites.
- **`on_ptt_wait`** handles the Step 4 `PttWait` of both arms and returns `ControlFlow<TxExit>`.
  `ClockJumped` drops every frame through `drop_frames_for_clock_jump`. `Interrupted` stops the
  worker on shutdown and sends nothing, and on an F8 abort it fails each frame's `TransmitComplete`.
- **The golden.** `pancetta/tests/fixtures/tx_abort_transcripts.golden` has 20 cells: a single
  frame and a two-item bundle, aborted before PTT (shutdown, operator) and in the PTT lead and
  during playback (shutdown, operator, disarm, supersede). Before PTT, `wait_for_ptt_instant`
  watches only shutdown and the abort flag, so disarm and supersede have no cell there. Service
  stops (`tx_halt`, the SWR guard, the WSJT-X and TUI relays) set `abort_current_tx`, so the
  operator cells cover them. `coordinator::tx::abort_transcripts::abort_transcripts_match_golden`
  runs all 20 at once in 35 to 45 s. Bless with `PANCETTA_BLESS_TX_ABORT=1` (only `=1` writes)
  from the base commit only, never on refactored code. The module uses only pre-PAN-322 items, so
  it can be copied into a worktree at `git merge-base origin/main HEAD` and run there.
- **The real worker, not `coord_sim`.** `pancetta/tests/coord_sim.rs` copies the decision chain and
  never starts the TX worker. The cells run the real worker on a real `MessageBus` through
  `worker_gate_tests::worker_harness_with_clock`, with `ptt_lead_ms = 2000`, a clock offset
  that expires the remote arm, and `max_concurrent_qsos = 2` for bundles.
- **Per-channel format.** Each cell lists `pre|post <channel> <event>`, split at a marker id from
  the bus's global counter. Channels go in the order hamlib, autonomous, qso, tui, audio, each in
  arrival order. One merged order changed between runs in the shutdown cells, because the
  `PttGuard` drop task's PTT-off races the TUI messages. Per-channel order was stable in 5 runs.
  The test checks order directly where the code awaits in sequence: in every disarm and supersede
  cell the first post-action `SetPtt(false)` precedes every post-action Autonomous, Qso and
  diagnostic message, and in playback disarm and playback operator aborts it also precedes
  `AudioFlush` (PAN-91). In playback operator aborts the `AudioFlush` precedes every post-action
  Autonomous and Qso message (PAN-642).
- **Asymmetries kept on purpose.** After an F8 abort before PTT the single-frame arm clears the TX
  strip, but the bundle arm sends nothing, so its deferred rows stay on screen. A pre-slot
  supersede is always `NotViable`. `schedule_tx` marks any slot but the current one `deferred`,
  and before the target slot starts the current slot is the previous one. The superseder is
  requeued for its own slot. In a two-item bundle the other QSO's frame is abandoned with a
  failed `TransmitComplete`, the PAN-279 rule.
- **Unit tests only.** `PttWait::ClockJumped` has no wall-clock seam in the worker, so only
  `on_ptt_wait_tests` reaches it. The golden's cells take no pivot, so unit tests on
  `on_sleep_outcome` cover pivot unwinding on a pre-slot disarm, for both shapes. The real worker
  cannot reach the single-frame Step 6 `Replace` and `Bundle` handling, and only
  `supersede_rekey_tests` exercises those outcomes, on `supersede_and_rekey_or_bundle` itself.

## A stopped transmission's unplayed audio is flushed (PAN-642, 2026-12-25)

Unkeying does not stop the audio already queued for output. The relay appends each
`AudioOutput` to the output ring unless it carries `flush_first: true`, and the ring holds about
16 s. A stopped frame or tone kept draining in real time while unkeyed, so anything keyed
within its unplayed length (up to about 12 s) aired it first: a tune or manual key-down after
an F8 halt, or the next slot's frame after F4 stopped a tune early. That frame was also pushed
late, cut off by its own playback timer and still reported as sent. Only the PAN-135 remote
disarm flushed.

Three stop sites now unkey through `PttGuard::release` first (PAN-91 order), then send the
PAN-135 confirmed `AudioFlush` (`flush_stopped_audio_confirmed` in `tx/ptt.rs`), then report:

- An F8-class halt during Step 8 playback, single frame or bundle: `on_sleep_outcome`'s
  `AbortedByOperator` arm in `SleepPhase::Playback`, release context `"Operator halt mid-TX"`.
  Every abort-flag setter (TUI halt key, tune toggle-off, TX policy to Disabled, WSJT-X halt,
  the shared `tx_halt`, the SWR guard) reaches this one arm.
- A tune stopped before its natural end: release context `"Tune stop"`.
- A Step 8 multi-TX supersede that requeues a single `TransmitRequest`:
  `supersede_multi_reenqueue` returns `true` for it, and the Step 8 caller flushes. That frame
  keys through the first pass with `flush_first: false`, possibly in the same slot. A requeued
  bundle already enqueues with `flush_first: true` (PAN-294), so it is not flushed twice.

The stop flush waits at most `FLUSH_ACK_MIN_WAIT` (250 ms) for the ack, never until the
frame's playback end as the disarm flush does: a halt must not wait out the frame, and no ack
ever comes in `--no-audio`, stub or replay modes or on a slow callback. Without an ack it logs
`<Operator halt|Tune stop|Supersede>: audio flush not confirmed by the audio thread within 250
ms; the stopped transmission's unplayed audio may still be queued` at `warn` and moves on. The
TX badge can clear up to 250 ms later in those modes; `ptt_active` still clears at `release`.
The disarm flush keeps its own deadline and error text; both share one send, resend and ack
loop (`flush_audio_until`), and the outcome enum is now `FlushOutcome`.

Left as they were: the single frame's first-pass enqueue (`flush_first: is_rekey`), the
bundle's `flush_first: true`, the tune's `flush_first: false` enqueue, drive calibration
(it clears its carrier before unkeying), the remote-disarm arm, the pre-slot operator abort (no
audio was routed; its unkey stays the guard's `Drop`), a tune that runs to its end, and
shutdown (the worker exits). The abort golden gained one `post audio AudioFlush` line in
`[Single/Playback/Operator]` and `[Bundle/Playback/Operator]`, re-blessed from the base commit
(I45).

Limits: up to about 50 ms of leftover airs between the abort flag and the worker's poll. The
Step 7 `Denied` re-key arm still leaves the aborted frame's tail queued (PAN-135's follow-up).
So does a single-frame Step 8 supersede that ends `NotViable`: its superseder is deferred to its
own next slot, by which time the tail has drained, but a key-down that slips in first (for
example after that superseder is refused before PTT) could still carry it.
A flush that times out the 20 ms `queue_output` handshake stays pending and can clear a later
frame's audio (PAN-135's limit). With rig control off and no developer TX opt-in, the
`RigControlOff` mute (I18) refuses the frame before PTT, so no audio is queued (PAN-617).
