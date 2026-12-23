# What will bite you about the plain front end?

`pancetta --plain` (PAN-571) is a third front end for screen-reader
operators. It takes the TUI runner's place at the one spawn site in
`start_tui_pipeline`, reads the same `TuiMessage` stream and sends the same
`TuiCommand` values, so every presence, policy and transmit gate applies
unchanged ([I46](../../docs/invariants.md#i46)). These are the traps.

1. **The TUI's message handler rang the bell.** `TuiRunner::handle_message`
   wrote BEL (`\x07`) to stdout for `TuiMessage::AlertBell`. The handler body
   now lives in `App::apply_message` for both front ends, but the BEL write
   stays in `TuiRunner`; `App::apply_message` must never touch stdout, or BEL
   lands in a screen reader's text stream. `--plain` prints `alert` instead.
2. **A `spawn_blocking` stdin reader holds the process open.** Tokio waits
   for blocking tasks at runtime shutdown, and a blocked `read` on stdin does
   not return until the pipe closes: a measured exit took 6.00 s against
   0.31 s for a detached `std::thread`. The reader is a detached thread whose
   handle is dropped, and it decodes lossily so invalid UTF-8 cannot end the
   session.
3. **The relay repeats an Autonomous status every slot.** It sends
   `StatusUpdate { component: "Autonomous", .. }` with every
   `AutonomousStatus`. `--plain` prints a status text only when it differs
   from the last one printed for the same component, or the operator hears
   the same line every 15 s. Every command it sends forgets those texts, so a
   refusal that repeats word for word (a second `cq` under a Disabled policy)
   is still read.
4. **Stations alternate periods.** An FT8 station transmits every other
   period, so one period shows only half the band. `list` and `needed` read
   callsigns heard in the pending period and the last two flushed ones, and a
   callsign keeps its number until the band or mode changes, so `call 3`
   reaches the station just heard as 3.
5. **There is no slot-end message.** The quiet summary flushes after a
   1000 ms gap with no new decode, or 5000 ms after the period's first
   decode, measured with `Instant`. Slot arithmetic (`/ 15`, `% 15`) in
   `pancetta-tui/src` would break I43 and `slot_clock_invariant.rs`.
6. **`h` is not a halt.** The TUI's `h` (`TuiCommand::StopTx`) aborts the
   frame in flight, but an active QSO can key again next period
   (`pancetta/src/coordinator/tx_halt.rs`). `stop` maps to `h` and says so;
   `estop` maps to Shift+Q (`OperatorEmergencyStop`), the full halt.
7. **Presence comes only from the input path.** The TUI stamps the shared
   `last_input_ms` atomic only in `handle_key_event`. `--plain` stamps it for
   every typed line, before parsing, and never for printed output, a received
   message or end of input; an unattended pipe must not look like an operator.
8. **Logging needs no change.** `init_logging` installs the stdout console
   layer only for `--headless`, so a `--plain` run already keeps tracing in
   `<data-dir>/logs/` and off stdout. Turning the console layer on for
   `--plain` would mix coloured log lines into the operator's text.
