# What will bite you about the TX indicator?

PAN-635 made the title-bar ` TX ` badge (and the `--plain` `transmit
started`/`transmit ended` lines) follow whether the rig is keyed. The TX
worker's `TxStatus` edges and the manual toggle's own edge are the fast path;
`coordinator::tx_indicator::TxIndicator` forwards them and, on the TUI relay's
2 s health tick, corrects the badge from `spot_call::keyed_level`. The `p` key
(`tui_relay::manual_ptt_toggle`) reads the same level. Five things are easy
to get wrong when you touch it.

## Bit 1 of `gain_tx_gate` clears in only two places

`tx::send_ptt_command` sets bit 1 when it enqueues a key-down. It clears when
the Hamlib command loop sees a PTT-off acknowledged, and (since PAN-635) when
the PTT safety watchdog's forced unkey or its retry of a rejected unkey
succeeds. The teardown fallback PTT-off, a new generation's startup PTT-off,
a key-down the command loop discards, and (since PAN-651) a key-down queued
behind an acknowledged PTT-off and then discarded or drained by a Hamlib
restart leave it set. Those
over-report "keyed": the badge stays lit and the next `p` sends a PTT-off that
clears it. Do not add a clear without the rig's acknowledgement. Both clears
(`hamlib::clear_keyed_level_after_acknowledged_unkey` in the command loop and
`hamlib::clear_keyed_level_after_forced_unkey` in the watchdog) run
concurrently with key-down enqueues, so both keep bit 1 while
`GainSafety::key_down_pending()` is true or a key-down is mid-enqueue
(PAN-651); the watchdog's also keeps it when `gain_tx_epoch` moved during its
`set_ptt(Off)`. A bare `fetch_and(!2)` in either would read "not keyed" with a
key-down in Hamlib's queue, and a spot call would retune behind it. It must not clear
first and re-set after: a spot-call recheck reading in between passes and
enqueues a retune behind the queued key-down (PR #895 review). The checks run
inside its compare-and-swap. Keep the clear inline in the watchdog, before the
tracker lock is released: a mode retune holds `ptt_sync_gate` while it waits on
that lock, so a clear deferred to a task waiting on the gate makes the retune
read "keyed" and refuse. The watchdog only `try_lock`s the gate: it holds the
tracker lock, and `retune_for_mode` takes the gate and then the tracker.

## The level lags a PTT-off enqueue

Bit 1 clears only after the rig acknowledges, 2 to 3 ms after the enqueue on
a zero-delay mock and a CAT round trip on a real rig. The worker sends its
stop edge right after its PTT-off enqueue. That is why `TxIndicator` leaves an
edge younger than `TX_EDGE_GRACE` (1.5 s) alone. Keep the grace below the 2 s
`RELAY_HEALTH_PERIOD`, or a skipped tick is followed by another skipped tick.

## The relay's first tick sends `TxStatus { active: false }`

`TxIndicator` starts with nothing told, so its first `publish_tick` sends the
idle level. The TUI already shows no badge and `--plain` prints nothing for
an unchanged state, so nothing changes on screen. A test that counts the
relay's TUI messages sees it.

## No harness builds `TuiRelayLoop`

The relay is built inline in a long coordinator method. Test the logic where
it lives: `TxIndicator` with injected `Instant`s and plain atomics, and
`manual_ptt_toggle` with a bare `MessageBus` and a registered Hamlib channel.
The end-to-end watchdog cases run on the real Hamlib loop with a `MockRig` in
`hamlib/tests/manual_ptt_level_tests.rs`; each sleeps about 15 s in real
time. The PAN-686 cases in `hamlib/tests/suspend_watchdog_tests.rs` inject a
manual clock through the coordinator's `test_arm_clock` seam instead, so the
watchdog's keyed time moves only when the test moves it, and each finishes in
a few seconds.

## Any `TxStatus` on the bus reaches the badge

The relay forwards `MessageType::TxStatus` from any source to the TUI. The
manual toggle relies on that: it sends its edge from `ComponentId::Tui` to
`ComponentId::Tui`. A new producer lights the badge too, and the next tick
corrects it to the level if it was wrong.
