---
id: qso-engine
title: How does the QSO engine work and why is it shaped this way?
kind: subsystem
status: current
maintainer: agent
sources:
  - pancetta-qso/src/qso_manager.rs
  - pancetta-qso/src/qso_manager/relevance.rs
  - pancetta-qso/src/qso_manager/transition.rs
  - pancetta-qso/src/qso_manager/relocation.rs
  - pancetta-qso/src/qso_manager/manual_calls.rs
  - pancetta-qso/src/autonomous.rs
  - pancetta-qso/src/exchange.rs
  - docs/DECISIONS/qso-engine.md
verified:
  commit: 6927e02c
  date: 2026-07-18
links:
  - overview
  - tx-scheduling
---
The QSO engine is the state machine in `pancetta-qso` that advances a contact
through the FT8 ladder (CQ → grid → report → RR73 → 73), driven by decoded
frames and gated by sender verification. Each QSO carries a
`CallInitiation::{Manual,Auto}` flag that splits policy: manual calls bypass the
self-duplicate gate and keep-call under a watchdog; auto calls keep the
duplicate gate and yield to a busy DX. Thresholds and watchdog bounds are
normative in the code and `docs/DECISIONS/qso-engine.md` — cited, not restated.
Spec: `docs/superpowers/specs/2026-04-02-end-to-end-qso-design.md`. A
2026-07-18 deep review (`docs/qso-tx-deep-review-2026-07-18.md`) re-audited
this whole engine end to end and shipped 5 batches of fixes — see that doc and
`docs/DECISIONS/qso-engine.md`'s own summary section for what changed.

## How it works

- **State transitions** — `determine_state_transition` / `is_message_relevant`
  (`pancetta-qso/src/qso_manager/transition.rs` and
  `pancetta-qso/src/qso_manager/relevance.rs`) advance state only on frames
  that pass verification. The CQer ladder now has resend resilience symmetric
  with the Caller ladder: a caller repeating their grid after missing our
  `SignalReport` in `WaitingForReport` re-triggers the SAME latched report (no
  SNR jitter) — `WaitingForReport` didn't have this arm at all before
  2026-07-18.
- **Sender verification** — every advance checks `from_station` == expected DX
  and frequency within tolerance (15 Hz initial, 100 Hz once established);
  mismatches are logged (`target: "qso.security"`), discarded, and emitted through
  typed `QsoEvent::MessageRejected` events as retained yellow Warn rows in the
  Shift+D Diagnostics overlay. `is_message_relevant` can reject a structurally
  matching frame before `determine_state_transition` runs, so it emits the same
  event for addressed-to-us partner mismatches instead of relying on the shadowed
  transition guard. Unrelated band traffic stays silent to avoid flooding the
  retained diagnostics ring. Origin: Security Review C-1/I-1
  (`docs/security-review-2026-04-29.md`); operator visibility: PAN-3.
- **Split-TX drift recovery** — `partner_freq` means “where we hear the DX,”
  including manual holds, collision nudges, and passband clamps as well as
  Hound/Fox. Two consistent off-frequency frames may relatch this receive-side
  location without moving our TX; only `metadata.hound` invokes the Hound/Fox
  carve-out and its protocol-specific QSY behavior.
- **Compound-callsign equivalence** — `exchange.rs::{base_callsign,
  callsigns_match}` treat a compound call and its bare base as the same operator
  mid-QSO, where WSJT-X/JTDX stall; conservative so impostors still reject.
- **Autonomous operator** — `autonomous.rs` classifies openings and drives Auto
  QSOs; OFF by default (the `a` toggle / `autonomous.enabled`). As of 2026-07-18,
  Auto QSOs in `RespondingToCq`/`SendingReport` get one small, safety-bounded
  resend instead of dying silently on the first missed reply, and
  `QsoEvent::QsoFailed` is actually emitted at every terminal producer now (it
  used to be dead — priority-scoring's failure backoff never fired).

## Why it is shaped this way

Manual and Auto diverge because an operator explicitly choosing a DX has
different duplicate/backoff semantics than unattended initiation (which also
carries an FCC-presence obligation). Admission and keep-call are still bound by
the half-duplex [[parity-rule]] and the [[tx-scheduling]] gate.

- PAN-75 gotcha: `call_count` starts as an emission count. Reported unsent
  keep-calls roll back by newest `(qso_id, text)` within four slots, while pacing
  uses the ledger's last-emitted anchor. Opening calls and silently coalesced
  emissions stay counted. Do not use the restored `last_call_at` alone to pace
  rearm, or cap-truncated QSOs will re-enter the queue early.
- PAN-84: in `SendingReport`, the DX's first report (`None` to `Some`)
  advances both the stall detector and the manual watchdog. It grants one
  elapsed-watchdog pass without resetting `first_call_at` or spending a call.
  Once a report is latched, both identical and changed-value reports cancel
  a pending reprieve and preserve the stall count and generation. The
  `stall_detection_tests` tests `the_dx_s_first_report_advances_a_sending_report_qso`,
  `first_dx_report_grants_exactly_one_expired_watchdog_reprieve`, and
  `a_repeated_dx_report_is_still_not_forward_progress` cover this distinction
  in `pancetta-qso/src/qso_manager/tests/stall_detection_tests.rs`.

## Persistent duplicate history (PAN-260)

Autonomous admission checks the ADIF-derived index and completed session history by callsign and band within the configured rolling window. Audio offsets do not define duplicate identity. Production requires readable history; errors refuse automatic calls while manual calls remain available. Live and replay startup seed dated worked history for all bands before readiness. The display and ranking keep all-time worked status even outside the admission window. Replay builds its index in memory and does not write the real log directory.

PAN-261 pounce admission uses the already-computed candidate tier when
`pounce_min_tier` is set. It replaces the idle and busy numeric thresholds;
combining them would wrongly refuse a rare ATNO with a modest weighted score.
Rarer tiers win, then the weighted score breaks ties. Unset preserves existing
score ordering. Pins bypass watchlist expiry and alert when heard, but never
boost a score or initiate TX. Edits and completion removal converge through
`WatchlistEdit` to the autonomous task. See
[tier alerts and operator watchlist](../../docs/DECISIONS/2026-11-04-tier-alerts-and-watchlist.md).

## Never-call list gotchas (PAN-565)

- The automatic answer to a station calling us lives in the coordinator (`maybe_answer_caller`), outside the autonomous crate, so an autonomous-only check misses it.
- A `CallingCq` QSO latches any answerer unless gated; the never-call hit rides the same sender flag as the PAN-14 guard.
- `first_answer_at` is set only for answers to our CQ. Use `QsoProgress::partner_has_answered()` to ask whether a contact is in progress.
- `promote_pending_manual_calls` re-queues calls that fail to start, so a deterministic refusal there must drop the call explicitly.

## Never-call TUI and bundle gotchas (PAN-589)

- Bundle Step 4d cannot drop one member without a second re-encode (PAN-148 forbids it), so a listing that lands after Step 4b aborts the whole bundle for that slot; only Step 4b drops single members.
- The `Shift+E` save appends to the file's own `[never_call] calls` array. Never write the running list back: it can hold entries the file removed, which `merge_never_call_reload` keeps in force until restart.
- A TUI save fires the config watcher, so `Config reloaded` follows a `Shift+E` add, as it does after `Shift+W`.

## Missed-RR73 re-send gotchas (PAN-630)

- A stay arm sends nothing unless the state value changes, because of the reply gate in `process_message_for_qso` (`new_state != old_state || is_manual_regression`). Refreshing `started_at` fires the gate and restarts the timeout.
- Decoders emit several copies of one decode and nothing deduplicates them before the QSO manager, so a re-send arm needs a per-slot guard.
- `determine_state_transition` runs under the `qsos` write guard and cannot read metadata or history, so the re-send count is passed in.
- The default relevance arm routes any to-us frame within 100 Hz into an established QSO. A transition-arm `reject_sender` on such a frame shows a `qso.security` warning to the operator, so add a partner-only relevance arm first.

## Confirmation wait gotchas (PAN-631)

- PAN-673 keys the extension on the RR73 attempt id and its `started_at`, so a stale report never extends the wait.
- PAN-684: an operator re-send of the RR73 retargets the tracked attempt in `charge_frame_locked` and keeps the current extension until the new attempt's report sets or clears it.
- The extension is a duration, which keeps PAN-296 watchdog anchors working.
- An RR73 has no keep-call ledger entry, so `record_scheduled_tx_slot` still returns `NoMatchingAttempt`.
- Count deferred RR73s on air from the PAN-673 log line, not `TX_DEFERS_COUNT`.
- `WaitingForConfirmation` waits `confirmation_timeout_slots` (3) slots of the live mode, read from `active_slot_ns` and compared in milliseconds. Every other state still compares whole seconds against `cq_timeout` or `report_timeout`.
- The ordinary wait counts from the state's `started_at`, the R-report decode. The 73 is due about two slots later, so a two-slot wait leaves only the ticker phase as margin.
- The timeout check runs on a 5 s ticker, so retirement lands 0 to 5 s after the wait runs out. Tests call `check_timeouts_at` at the boundary instead of asserting an exact retirement time.
- A test of the rework-grace exemption must start from a contact already older than the wait, or it passes without the exemption.
