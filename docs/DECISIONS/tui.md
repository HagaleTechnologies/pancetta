<!-- Covers: TUI. Content moved from CLAUDE.md 2026-07-07.
     For current behavior trust the code and specs in `docs/superpowers/specs/`. -->

# TUI

## TUI redesign — 4 activity views + TX-placement instrument + global focus + mouse (2026-07-03, 5 PRs)

`pancetta-tui/src/{app.rs,view.rs,ui/{mod.rs,tx_placement.rs,station_card.rs},tui_runner.rs}`, `pancetta-qso/src/{frequency.rs,autonomous.rs}`, `pancetta/src/{message_bus.rs,coordinator/{autonomous.rs,tui_relay.rs}}`, `pancetta-config/src/tx_placement.rs`: a ground-up TUI redesign, subagent-driven-development, spec `docs/superpowers/specs/2026-07-03-tui-redesign-design.md`, plan `docs/superpowers/plans/2026-07-03-tui-redesign.md`. **4 activity views** (`view::ActiveView` = Operate/Hunt/Run/Monitor, `v`/`V` cycles, persisted to `~/.pancetta/tui_state.json`): Operate (default, unchanged layout until the instrument swap below), Hunt (DX Hunter full-width + a CQs-only-filtered Band Activity — the filter lives in `App::displayed_messages()` itself so cursor/renderer/Space all agree on what's visible), Run (Callers full-width for pileups), Monitor (the original big-waterfall view, explicitly untouched by everything else in this redesign). **TX-placement instrument** (`ui/tx_placement.rs`) replaces the waterfall in Operate/Hunt/Run: a vacancy-first 5-row panel (openness strip color-coded by per-slot [First/Second, i.e. even/odd] clear flags, live-QSO stream markers, a ranked BEST-frequency list, a park line, a frequency axis) computed via `AutonomousOperator::placement_snapshot()` in the coordinator's autonomous tick from the exact same `SmartFrequencyAllocator`/history/spectral-snapshot the real autonomous decision path uses -- the single-scorer invariant: the display never diverges from what autonomous would actually pick (a CQ-mode live-spot rarity boost initially missing from the display was found in review and fixed by extracting it into one shared function both paths call). Operator interactions: Left/Right steps the ranked list, Enter parks via the existing `TuiCommand::SetTxOffset` (same command the pre-existing `o` modal uses -- no new TX path), `z` zooms to a top-10 table, edge-triggered degradation warnings (transient TUI status line + persistent coordinator `DiagnosticEvent`) fire once when a parked frequency's coverage worsens. **Opt-in (default OFF) auto-repark** (`[tx_placement]` config) is the only feature in this whole redesign that autonomously writes to a live TX-affecting atomic (`tx_offset_hold_hz`) -- gated by a pure 5-case safety contract (never while any QSO is active -- verified zero `.await` between the live-QSO check and the write, plus an architectural backstop: the atomic is only ever consulted at new-manual-QSO-open time, latched once, never re-read for an in-flight transmission) and fails closed on a poisoned lock. **Global station focus** (`App::focused_callsign()`, Phase 1): one callsign-pinned focus shared across every panel (compound-aware via `pancetta_core::callsign`), with a two-tier highlight -- the focused station (bold+accent, any panel) and every engaged (live-QSO) station (green bullet+underline, every list, all the time -- the multi-TX visibility gap the old single-TX-marker waterfall couldn't show). Space acts on the global focus from any panel. **Station card** (`ui/station_card.rs`) replaces the Station Info panel entirely (`ActivePanel::StationInfo` removed) with a 3-line summary of the focused station; live S-meter/audio-level/device info moved to the status bar. **Mouse support** (Task 19): click any row to focus+pin it (mirrors Tab+arrows); click the TX-placement openness strip to park there (collision-aware -- refuses with a warning if the clicked bin is busy in both windows). A shared pure `view_rects`/`hit_test` pair is the single source of truth both the renderer and the mouse handler read, so a click always maps to what's actually on screen. **Key-binding changes:** `v`/`V` (view cycle), `z` (panel zoom, orthogonal to the active view), `1`-`5` renumbered (Band/QSO/Callers/DX/Placement -- Station Info's old slot 5 dropped), `x` (clear decodes) now requires a confirming second press within 3s.

## DX-activity panel (#41)

`pancetta/src/coordinator/qso.rs`, `pancetta-tui/src/ui/qso_status.rs`: a band-wide `DxActivityMap` (callsign → latest decoded-frame summary, 150s TTL + 256-entry cap) written by the decode loop via `record_dx_activity`; pure `dx_activity_summary` renders "calling CQ" / "→ W1XYZ R-12" / "→ us -09" (says "us" when directed at our station; compound-aware). `build_active_qso_snapshot` enriches each `ActiveQsoSnapshotItem.dx_last_activity` (compound-aware lookup), threaded through `ActiveQsoBanner` → `QsoStatus` → a "DX: …" line in the QSO-detail panel — so even before the DX answers, the operator sees whether they're working someone else, calling CQ, or coming back to us.

## Pending frequency-drift confirmation surfaced to the operator (PAN-142, 2026-09-12)

Same `ActiveQsoSnapshotItem` → `ActiveQsoBanner` → `QsoStatus` pipeline as the DX-activity panel above, one more pair of fields: `pending_freq_drift_hz`/`pending_freq_drift_since` mirror `QsoMetadata::pending_freq_drift` (the two-strike anti-spoof frequency-drift-confirm candidate, `maybe_confirm_frequency_drift_at` — see `docs/DECISIONS/qso-engine.md`), rendered as "Drift candidate: N Hz, confirming, Xs ago" in the QSO-detail panel next to the "DX: …" line. Before this, a QSO silently waiting on a second confirming sighting (about to self-heal in the next slot or two) looked identical to one genuinely stuck (auto-sequence re-sends the same message either way) — recurred across 3 live incidents (LU7LRP, K6L/#245, W6O) with the operator reaching for a manual override without knowing whether it was actually necessary. Cosmetic only; no TX-path/relevance-gate behavior changed.

## Tri-state global TX policy

`pancetta_core::TxPolicy` = `Full` | `RespondOnly` | `Disabled`, default `Full`: the operator's master TX switch, stored in the coordinator as `tx_policy: Arc<AtomicU8>` (orthogonal to `autonomous_enabled_runtime`). Operator cycles it with `g` in the TUI (Full → RespondOnly → Disabled → Full); Shift+Q emergency stop forces `Disabled`. Each state is echoed back as `MessageType::TxPolicyStatus` → `TuiMessage::TxPolicyUpdate` and rendered as a **bold, color-coded title-bar banner** (GREEN "TX: FULL", YELLOW "TX: RESPOND-ONLY", RED "TX: DISABLED — RX ONLY"). In replay sessions, the banner instead reads `TX: REPLAY`, bold black on gray in both themes, from the first frame (PAN-355). The coordinator supplies its replay predicate through runtime-only TUI config; it is never saved. Policy cycling and TX gates still use the selected policy. Gating map: **Disabled** = hard mute at the TX worker (`coordinator/tx.rs`, both `TransmitRequest` and `MultiTransmitRequest` arms) — never keys PTT / plays audio / modulates, consumes the request, reports a failed `TransmitComplete` + clears the TUI TX view. **RespondOnly** = suppress *initiations only*, gated at the sources: `StartCq` + `CallStation` refused in `tui_relay.rs` (with operator warning), repeating-CQ loop stopped, and autonomous initiation items (the `qso_id == None` `OperatorAction::Transmit`s, i.e. CQ-self + hunt/pounce) dropped in `coordinator/autonomous.rs` while QSO-in-progress items (`qso_id == Some`) and `RespondToCaller`/`QsoEvent::MessageToSend` flow through normally. **Full** = everything (legacy behavior). Autonomous initiation additionally requires the `autonomous_enabled_runtime` gate open. A **NOW-SENDING / QUEUED** TX strip (`pancetta-tui/src/ui/mod.rs::render_tx_strip`) shows the keyed message text + audio freq and items dequeued-but-not-yet-on-air, fed by `MessageType::TxQueueStatus { sending, queued }` from the TX worker (lightweight scope: reflects the request the worker is currently scheduling, not a deep channel-backlog scan).

## TX-policy events wired into the Diagnostics overlay (2026-07-12)

`pancetta/src/coordinator/tx.rs`: observability-diagnostics-plan.md Layer 1's "Emission" item (the highest-value existing `warn!`/`info!` sites should *also* emit a `DiagnosticEvent`, not just log to file) is done for the `"tx.policy"` category — all 10 sites (TxPolicy-Disabled hard-mute for single-TX/multi-TX/tune, stale-TX-at-defer-time drops, stale-TX-at-key-time drops, per-item and whole-bundle multi-TX stale drops, backlog-coalesce reporting, non-TX-message re-enqueue failure) now call a new generic `emit_diagnostic(bus, target, level, text, qso_id)` helper alongside their existing log line, so these already showed up in the log file but now also show in the TUI's Diagnostics overlay (Shift+D) live. The `qso.security` follow-up shipped 2026-07-31: `pancetta-qso` emits typed `QsoEvent::MessageRejected` events without changing state-machine return types or accept/reject decisions, and the coordinator translates them into retained yellow Warn rows with the rejected callsign. Routing-stage rejections in `is_message_relevant` are included because they can shadow the transition-level guards; explicit self-call refusals in `qso.rs` and `tui_relay.rs` use the same path while keeping their existing status messages. Same pass also fixed each site's own `target:` string for the co-located `tracing` macro call (`"tx.policy"` → `"pancetta::tx.policy"`) — the bare string fell outside the default `EnvFilter` directive (`pancetta={level},warn`) so `info!`-level lines were silently dropped from the log file too, a separate bug from the bus-wiring gap (found while fixing hb-062's FP filter, see `docs/DECISIONS/qso-engine.md`'s 2026-07-12 entry, which flags ~30 other sites across the coordinator + `pancetta-dx`/`pancetta-agent`/`pancetta-config` with the same tracing-target gap, not yet fixed). Tests: `coordinator::tx::tx_failure_diagnostic_tests::emit_diagnostic_carries_caller_supplied_target_and_level`.

With `qso.security` shipped, the scoped observability-diagnostics plan is complete: the structured Recent-QSOs ring/panel and optional per-QSO timeline persistence have also landed. Autonomous skip/pounce and keep-call-watchdog diagnostics remain possible follow-up emission sites, not blockers for the completed sender-verification visibility work.

## Station health panel — Layer 3 (2026-07-12)

`pancetta-tui/src/{app.rs,tui_runner.rs,ui/mod.rs}`, `pancetta/src/coordinator/{tx.rs,ft8.rs,tui_relay.rs,health.rs,mod.rs}`, `pancetta/src/main.rs`: closes `docs/observability-diagnostics-plan.md` Layer 3. Shift+S opens a consolidated "is the station healthy right now?" snapshot — audio/dsp/decoder liveness and decode timing (from the existing `PipelineHealth` tick), rig connection + TX-output-default (existing `App` fields), decode/watchdog panic counts (`DECODE_PANIC_COUNT`/`PANIC_COUNT` already existed and incremented correctly but had zero consumers outside their own module), and 4 new session counters: TX attempts/defers (new process-global `AtomicU64`s in `tx.rs`, matching the existing panic-counter pattern — no new locking/message-passing) and QSO-failed/TX-drop counts (TUI-side tallies from the existing `DiagnosticEvent` stream, sibling to the pre-existing `session_completed` counter — no new coordinator plumbing). Mirrors the Shift+D Diagnostics overlay's open/close pattern exactly, minus scroll state (a snapshot, not a scrollback).

**Surfaced a real cross-crate architecture bug along the way**: `pancetta`'s `Cargo.toml` splits it into a `pancetta_lib` LIB crate (all of `coordinator/`, including `tui_relay.rs`) and a `pancetta` BIN crate (`main.rs`, where `PANIC_COUNT` originally lived). A lib crate can never reach into its own bin crate — the original plan text's `crate::panic_count()` call from `tui_relay.rs` could not compile. Fixed by moving `PANIC_COUNT` + `record_panic()`/`panic_count()` into `coordinator/health.rs` (already in the lib crate) and re-exporting just those two functions at `pancetta_lib::coordinator::{record_panic, panic_count}` via the coordinator module's existing `pub use health::{...}` block (the same pattern already used for `classify_config_reload` et al.) — `mod health` itself stays private, so nothing else in `health.rs` becomes part of the lib crate's public surface. `main.rs`'s panic hook now calls `pancetta_lib::coordinator::record_panic()`.

Plan: `docs/superpowers/plans/2026-07-12-health-panel.md`.

## Keybindings single source of truth (2026-07-14, Onboarding Phase 2)

`pancetta-tui/src/keymap.rs` (new): the `?` help overlay (`tui_runner.rs::render_help_overlay`,
36 hand-maintained entries) and README's keybinding table (~40% wrong/incomplete, missing
`Shift+Q` EMERGENCY STOP among ~14 missing bindings) had drifted apart independently. Both now
read from one `KEYBINDINGS: &[KeyBinding]` table (39 entries — the original 36 plus `g`
cycle-TX-policy, `Shift+M` cycle-operating-mode, `e` cycle-decode-effort, which the overlay had
silently never gained). Each `KeyBinding` carries a `Category` (7 variants, doc-section grouping)
and an `essential: bool` (the 10 entries README's shrunk table shows). `render_markdown()`
generates `docs/KEYBINDINGS.md` (full reference, GENERATED header pointing at the regen command)
from the same table — drift-guarded by `keymap::tests::keybindings_doc_is_current`, same
philosophy as `pancetta-config`'s `merge_with` guard: a stale generated doc fails a test, not a
human review. `essentials_table_is_exactly_ten_rows` and `no_duplicate_keys` are companion
guards. Regen: `PANCETTA_REGEN_DOCS=1 cargo test -p pancetta-tui keybindings_doc_is_current`.
README's own keybinding table shrank to the 10 essentials + a link to the generated doc (or `?`
in the TUI) rather than trying to stay a second hand-maintained copy. Plan:
`docs/superpowers/plans/2026-07-13-onboarding-phase2-docs-truth.md` Task 7.

## RX input-device fallback badge + rigctld error surfacing (2026-07-14, Onboarding Phase 4)

Two "the RIG/AUDIO badge always has a reason" fixes from
`docs/superpowers/plans/2026-07-13-onboarding-phase4-five-minute-on-air.md` (doctor + wizard
rig step from the same plan are in `docs/DECISIONS/config-and-platform.md`'s 2026-07-14 entry).

**RX input-device fallback:** the TX-output side already surfaced a misconfigured/system-default
output device as a persistent TUI badge; the RX input side had the equivalent failure
(configured `[audio] input_device` not found, capture silently falls back — "the classic
decoding-the-built-in-mic trap") but only `warn!`-to-log. Mirrored the existing pattern end to
end across 8 files (`pancetta-audio/src/{stream,manager}.rs` record + expose the fallback;
`pancetta/src/coordinator/{mod,audio,tui_relay}.rs` latch an `Arc<AtomicBool>`, emit a one-shot
`MessageType::Error`, push a `TuiMessage` only on change; `pancetta-tui/src/{tui_runner,app}.rs`
+ `pancetta-tui/src/ui/station_info.rs` render a `⚠ RX→fallback device` badge). Additive only —
confirmed no TX-scheduler/armed-gate/parity/coalesce-window files touched, loopback QSO tests
unaffected. Known minor gap: `pancetta-tui/src/ui/mod.rs`'s separate compact status-line "dot"
(which shows TX-output status) wasn't extended to show the RX-input-fallback state — real but
small, out of this task's 8-file scope.

**rigctld failure surfacing:** rigctld spawn/model/connect failures previously only `warn!`-to-
file — invisible under the TUI's alternate screen, so a RIG ✗ badge had no visible reason. A new
`report_rig_error` helper (`pancetta/src/coordinator/hamlib.rs`) emits both an ephemeral
`MessageType::Error` and a retained `DiagnosticEvent` (`target: "rig.cat"`, Shift+D overlay) at
all four existing failure sites (suspicious `[rig.interface].port`, `rigctld` spawn failure,
unknown rig model, connect failure). The `rig_enabled` guard on the connect-failure site keeps a
disabled/mock rig silent — a missing guard there would have made every disabled-rig (the
default) station show a spurious rig error.

## Last-10-QSOs history panel (issue #165), landed 2026-07-19

The QSO Status panel's single-QSO-detail layout gained a compact history line
("✓K5ARH ✗JA1ABC ..."), most recent first, capped at 10 (`App.qso_history`). Wired via a new
`MessageType::QsoHistoryEntry` bus push (emitted from the coordinator's existing
`QsoEvent::QsoCompleted`/`QsoFailed` handlers, alongside the existing `ActiveQsosSnapshot` push)
relayed to a new `TuiMessage::QsoHistoryEntry`. "Successful" = `QsoCompleted`; any `QsoFailed`
reason renders the ✗ glyph (not color-only, for accessibility). The multi-QSO table view does not
get this line — only the single-QSO-detail layout.

## Shift+Q emergency stop is live in every modal (PAN-113, 2026-10-10)

`pancetta-tui/src/tui_runner.rs::handle_key_event`: the emergency-stop check now runs right after
the app write-lock, ahead of all 13 modal/overlay blocks (out-of-band ack, quit confirm, help,
audio picker, rig picker and its two bookmark sub-states, frequency entry, TX-offset entry,
composer, Diagnostics, Station Health, Recent QSOs). Each block ends in `_ => {}` +
`return Ok(true)`, so the old `Char('Q')` arm in the main match was dead whenever any of them was
open (P0 #2 in `docs/reviews/2026-09-05-product-review/lane1-tui.md`). One check ahead of the chain
was chosen over a `Q` arm per block (the pattern PAN-24 used for `k`) so a new modal can't forget
it. Any modifiers are accepted: PAN-112's Ctrl/Alt guard is for keys that start TX and does not
apply to the stop. The open dialog is left as it was. Each Esc closes one dialog layer, and the
Esc after the last layer clears the banner: two presses for the other dialogs, three from the rig
picker's bookmark list or bookmark-name prompt, whose first Esc returns to the picker form.
Accepted trade-off: in the composer, rig model and bookmark-name fields, Shift+Q (and
Caps Lock + q, which crossterm also delivers as `Char('Q')`) stops the station instead of typing
`Q`. The composer uppercases input and rig-model lookup ignores case, so lowercase `q` covers both.
Tests: `tui_runner::key_tests::shift_q_emergency_stops_through_every_overlay` and the four
`shift_q_*` / `modified_shift_q_*` tests beside it.

## Bare `k` aborts at once, no confirmation (PAN-263, 2026-11-03)

`pancetta-tui/src/tui_runner.rs::abort_selected_qso`: a bare `k` sends `AbortQso` for the
selected QSO immediately and shows "Aborting QSO with CALL", from any panel and through the
read-only overlays that let `k` through (PAN-21, PAN-24). With no active QSO it sends nothing and
shows "No active QSO to abort". Ctrl+K and Alt+K never abort. This reverses PAN-121 (#559,
2026-11-02), which put a "Confirm abort" y/n modal in front of `k`: the operator almost always
wants a quick cancel, so the modal, `App::pending_qso_abort` and its key/mouse routing were
removed. Shift+Q emergency stop is unchanged. Tests: `tui_runner::key_tests::key_k_*`,
`bare_k_aborts_through_why_overlay`, `ctrl_k_and_alt_k_do_not_abort_*`.

## Clock-skew alarm chip (PAN-114, 2026-10-10)

`pancetta-tui/src/ui/mod.rs` (title-bar alarm chain), `pancetta-tui/src/app.rs::PipelineHealth`:
the title bar shows `⚠ CLOCK {mag} {SLOW|FAST}` while the coordinator's clock-skew monitor reports
|offset| ≥ 0.3 s vs pool.ntp.org. `{mag}` is `{:.2}s` below 10 s and `{:.0}s` from 10 s up (a Pi
booted with no RTC can be a day off: `⚠ CLOCK 86400s SLOW`). SLOW means the local clock is behind
UTC (positive SNTP offset). It reuses the alarm slot and style (bold white on red) at the **lowest**
priority, after `AUDIO DEAD` and `DECODER STUB`, so it never competes with a second alarm chip for
width; only the highest-priority alarm shows.

Contract: `PipelineHealth.clock_skew_warning_s: Option<f64>` is `Some` only while the monitor is
warning, and `None` while the first probe is pending, when pool.ntp.org is unreachable, when the
clock is in spec, and right after a detected clock step. The threshold and all policy live in the
coordinator (`pancetta/src/clock_skew.rs`); the TUI only formats (`clock_skew_chip_text`,
`readiness::clock_skew_label` since PAN-89), because `pancetta-tui` cannot depend on `pancetta_lib`. The 2 s `tui_relay` health tick copies the value.

No key hint: a `— Shift+D` suffix truncated to `— S` at 120 columns. The Diagnostics overlay carries
the full `clock.skew` / `clock.step` text and the per-OS NTP fix. At 100 columns every alarm chip is
clipped to `⚠`; that pre-existing behaviour is unchanged.
Superseded by PAN-88 (below): the alarm became title-bar admit rank 4, shown whole or dropped, never
clipped. PAN-89 (below) then moved it out of the title bar into the readiness strip.

## Narrow-terminal layout: reserved clock, priority-fit chips, adaptive columns, scrollable help (PAN-88, 2026-10-12)

`pancetta-tui/src/ui/bar_fit.rs` (`BarSegment`, `fit_bar`, `bar_width`, `bar_spans`, `prefix_fit`),
`pancetta-tui/src/ui/mod.rs` (`title_rank`, `title_bar_segments`, `title_bar_left_line`,
`render_title_bar`, footer in `render_status_bar`), `ui/dx_hunter.rs` and `ui/callers.rs`
(`visible_columns`), `pancetta-tui/src/tui_runner.rs` (`help_overlay_geometry`, `help_body_lines`,
help key branch): at 80×24 and 100×30 the title bar lost the UTC clock, DX Hunter's headings read
`G S R R L P`, Callers' read `SN Fr A Fl`, the footer ended in `q:Qui`, and the `?` overlay silently
cut off every binding past row ~17, including `Shift+Q`.

Title bar: the clock is drawn in its own `Length(12)` rectangle at the right edge, so geometry, not
arithmetic, guarantees it (a 40-character callsign can't clip it). The other chips go through one
ordered step list (`title_rank`): each chip has an admit step (compact form if it has one) and,
with a compact form, an upgrade step; steps apply greedily by rank and a step that overflows is
reverted without blocking later ones. Callsign and TX policy are pinned. Admit order: live `TX`,
`⏸` pause prompt (compact `⏸ CQ PAUSED: press a key`), mode, frequency/band (compact
drops `MHz`), `FOX`, `SPLIT` (compact drops the TX frequency), view chip, held TX offset (compact
drops `(HOLD)`), `FREQ: HOLD/AUTO`, `QSOs: n`, `DEC: preset`; then restore `MHz`, the full pause
text, the split frequency, `(HOLD)`, add the grid, restore the decode milliseconds, add
`Pancetta TUI`. #171's own-entity rule stays the final step: shown after the grid only if the grid
made it in and the entity still fits. When the row fits, every step succeeds and the row is
byte-identical to before. Rejected: "full form first" dropped the frequency at 80 columns under
load; "compact first" let `Pancetta TUI` crowd out `DECODE: AUTO 0ms` at 100 columns.

Columns: DX Hunter and Callers follow Band Activity's column-enum pattern. `visible_columns(width)`
walks a priority list, adding each column's minimum width plus 1 of spacing, and stops at the first
that doesn't fit (prefix rule: monotonic, so widening never removes a column). The budget is
`width − 2` borders `−` the 2-column `▶ ` highlight, reserved even when unfocused so the set doesn't
jump on Tab. DX Hunter priority: Call, Entity, SNR, Pri, Last, Rarity, Grid, Rpt, Src, Why (Operate panel
32 → Call/Entity/SNR; 40 → +Pri; 48 → +Last; 53 → +Rarity; 64 → the original nine; 89 → +Why).
Callers priority: Call, Msg, SNR, Flags, Age, Freq (32 → Call/Msg/SNR; 40 → +Flags; 48 → +Age;
53 → all six). Callers `Flags` narrowed 12 → 9 (`BUSY WKD` fits; the rare three-flag case reads
`BUSY MINE`). Empty states read `No DX` / `stations` and `No one` / `calling`.

Footer: the key hints use the same `fit_bar`; `?:Help` and `q:Quit` are pinned and
`Space:Call/Reply` shrinks to `Space:Call` first, which is exactly what 80 columns needs.
PAN-388 replaced the fixed hint list with per-panel hints and a pinned view name; the fit rules above still apply.

`?` overlay: the body scrolls by rendered line (↑/↓, PgUp/PgDn by a page, Home/End), clamped in
the key handler against the real terminal size (80×24 when there is none, as in unit tests) and
again in the renderer. Descriptions wrap at word boundaries with a hanging indent under the
description column. While the list can't fit, the footer reads
`↑↓ PgUp PgDn scroll · a–b of n · Shift+Q EMERGENCY STOP · Esc close`; when it fits, the overlay is
unchanged (`Press Escape or ? to close`). The scroll keys are modal-only, so per `keymap.rs` they
are documented by the modal footer, not `KEYBINDINGS`; `docs/KEYBINDINGS.md` is unchanged.
`App::help_scroll` resets to 0 every time the overlay opens.

PAN-89 moved the health alarm (audio dead, decoder stub, clock skew) out of the title bar into the
readiness strip, so the alarm segment and `title_rank::ALARM` are gone; the readiness strip doesn't
touch title-row fitting.

Known gap: `crossterm::Event::Resize` is unhandled and `App::handle_resize` is never called, so
`App::terminal_size` stays at its 80×24 default and mouse hit-testing maps clicks against 80×24
geometry on every terminal size. Separate defect, not fixed here. Out of scope too: vertical
layout tiers (idle TX-placement collapse, QSO Status/Hunt height tiers) and status-line truncation.
Tests: `bar_fit::tests`, `ui::view_render_tests::title_bar_*` / `*_headings_are_whole_words_*` /
`footer_key_hints_*`, `dx_hunter::tests::visible_columns_*`, `callers::tests`, and
`tui_runner::key_tests::help_overlay_*`.


## Slot and parity clock in the title bar (PAN-352, 2026-11-11)

The shared title row starts with `[E ▮▮▯▯▯▯ 06s │ TX:O]`. It shows current
slot parity, six rounded progress cells, whole elapsed seconds and resolved
station TX parity. Unknown TX parity is `-`. FT8 uses 15 s, FT4 7.5 s and
FT2 3.2 s slots. Slot and UTC clocks use the same instant on each frame.

The slot chip has admit rank 1, just below pinned callsign and TX policy.
If it cannot fit, every droppable chip is hidden, including the application
name. Pinned state and UTC can outlive it under extreme width pressure.
The title row also appears on the too-small screen, with contest scores
starting on row 1. The panel minimum stays 80×20.

The decode chip retains the preset only. Elapsed milliseconds and budget
exhaustion remain in Shift+S station health. At 80 columns with live TX and
the presence-pause prompt both active, the pause prompt can drop to keep
the clock. It returns when TX clears, or fits from 85 columns with a
six-character callsign. This follows the clock's last-item-dropped rule.

## Readiness strip — durable blockers vs acknowledgeable warnings vs transient status (PAN-89, 2026-10-12)

`pancetta-tui/src/readiness.rs` (model), `pancetta-tui/src/ui/readiness_strip.rs` (render),
`pancetta/src/coordinator/readiness.rs` (snapshot + publisher). Supersedes the PAN-114 "title-bar
alarm slot" placement above.

**Three surfaces.** Row 1 of every view (and zoom) is the readiness strip: a TX verdict chip
(`… CHECKING`, `✗ TX HELD`, `■ RX ONLY`, `◌ TX WAIT`, `⚠ TX OPEN`, `✓ TX READY`) followed by one chip
per active condition, rebuilt every frame from typed `App` state. The status line stays the
transient-activity surface; decodes no longer write it (Band Activity lists them, `Msgs: N` counts
them, and the echo was what erased errors within a second of busy band). The Shift+D ring stays
history.

**Severities.** Blockers (red: PTT may still be keyed, rig control restarting, rig CAT link lost, TX
audio output dead, audio input dead) stay until the condition resolves; `!` cannot hide them.
Warnings (yellow: clock skewed/unverified, decoder stub, TX → system default, RX fallback, input
silent, RF-but-no-decodes, supervisor degraded, sticky error alerts) stay until resolved or
acknowledged with `!`. Notices (cyan: rig control not ready, rig command queued/applying) are
short-lived waits. Clock skew is now a yellow, acknowledgeable warning: it does not hold TX and a
non-dismissable red item would be permanent noise for a known-skewed portable station.

**Episode-scoped acks.** `App::prune_acknowledged_readiness` drops an ack as soon as its condition is
no longer active, so a recurrence shows again. The degraded ack is keyed by the summary text, so a
changed summary shows again. `TuiMessage::Error` (incl. startup config warnings) becomes a sticky
alert (dedupe by text while unacknowledged, ×N count, cap 8). Acks are session-only.

**Gate parity.** The verdict reads `StationReadiness.tx_mute_causes`, built by the coordinator's
display-only `tx::tx_mute_causes`, which lists every active cause in `tx_hard_mute_reason`'s order.
`tx_mute_causes_first_matches_tx_hard_mute_reason_for_every_input_combination` proves the first cause
equals the gate's reason for all 288 input combinations. `tx_hard_mute_reason` itself is unchanged.

**`ptt_off_unconfirmed`.** Latched where Hamlib teardown retains the PTT watchdog because PTT-off
could not be forced, and (PAN-272) where the command loop's `SetPtt{false}` fails while the PTT
watchdog tracker is armed, which keeps the watchdog retrying the unkey; cleared only by a rig-accepted PTT-off (teardown success, the startup
unkey, the PTT watchdog's forced off, a command-loop `SetPtt{false}`). Orphan release is not a
confirmed unkey and does not clear it. The falling edge adds `PTT-off confirmed by the rig —
stuck-PTT warning cleared` to Shift+D. It does not mute TX: that is a TX-safety policy change for its
own ticket.

**Other findings.** `ui/station_info.rs`'s RIG / TX→default / RX→fallback badges have been unrouted
since Task 18 (the file was deleted in PAN-387), so those conditions were invisible in every view; the strip now carries them. The
Shift+S TX-audio row was inverted (green for the misconfiguration) and is fixed; Shift+S gains a
readiness section (acknowledged items marked `(ack'd)`), an RX-input row and a clock row. Because
the readiness section can outgrow the panel (at 80×24 about four items fit before the rig, audio and
clock rows clip), Shift+S scrolls by rendered line (↑/↓, PgUp/PgDn, Home/End), clamped like the `?`
overlay and reset on open; the bottom border shows `↑↓ PgUp PgDn scroll · a–b of n` only while it
overflows. Tests: `ui::view_render_tests::health_panel_scrolls_to_rows_clipped_at_80x24`,
`tui_runner::key_tests::health_panel_scroll_keys_are_clamped_and_reset_on_reopen`. The strip's row
also leaves Operate's right column 11 rows at 80×24, where the 20% station card is borders only and
Callers had no row under its header; below 3 card rows Operate drops the card and splits the column
50/50 between DX Hunter and Callers, as Hunt hides its card on short terminals. Larger sizes are
unchanged (`ui::view_render_tests::callers_shows_a_caller_row_at_80x24`). The supervisor's degraded summary is shared state sorted by component name instead of a 5 s overwriting
`StatusUpdate`.

**Out of scope.** Remote-operator arm/control presence (remote gateway sends stay additive-only and
the contract lives in dispensa), the SIGTERM/quit shutdown PTT-off path (runs after the TUI exits),
any change to the TX gate, per-command "saved / sent / confirmed / applied" tracking beyond rig
frequency/split, and persisting acks.

## Rig picker re-enumerates serial ports on open (2026-10-17, PAN-60)

**Problem.** PAN-59's `i` rig picker got its serial-port list once: the coordinator called
`serialport::available_ports()` in a one-shot startup block of the relay task, directly on the
async runtime, and never again. A rig plugged in while pancetta ran never appeared, so switching
rigs still needed a restart, the complaint PAN-59 was filed for. The `d` audio picker's startup-only
push was the model, but audio devices are present at boot and a newly plugged-in rig is not.

**Shape.** Opening the picker (`i`, closed→open only; `i` typed inside it is a Model character)
sends `TuiCommand::RequestRigConfig`. The relay arm calls
`pancetta/src/coordinator/tui_relay.rs::spawn_rig_config_refresh` and returns to `try_recv` at once.
The helper spawns a detached task that runs `enumerate_serial_ports` (the only `available_ports()`
call under `coordinator/`) through `spawn_blocking`, then takes the config read lock, builds the
`TuiMessage::RigConfigUpdate` from `cfg.rig`, and `try_send`s it while still holding the guard. The
startup push uses the same helper, so the runtime never blocks on enumeration and the command loop
starts without waiting for it. Single-flight: an `AtomicBool` claimed with `swap(true)` and released
by a `Drop` guard in the task (normal end, enumerator panic, or the runtime dropping the task at
shutdown); a request made during a refresh spawns nothing and is answered by that refresh's reply.

**Why this shape.** The relay loop also carries Shift+Q, StopTx, TogglePtt and AbortQso, and the
PAN-59 I4 rule (on `SelectRig`'s arm) forbids awaiting slow work inline; awaiting `spawn_blocking`
still suspends the loop. The two registered workers exist because queued disk writes must survive
shutdown; a read-only enumeration has no such need, so it follows `SelectRig`'s unregistered
`tokio::spawn`. Single-flight caps parked blocking-pool threads at one if a Windows serial driver
stalls SetupAPI, and keeps replies in order. Reading config after enumerating means a switch made
before a reopen is in the reply (the PAN-59 "no re-push after a switch" finding). Holding the read
guard across the send orders the reply against the bookmark worker, which commits under the write
lock and sends `RigBookmarksUpdate` after releasing it, so a stale bookmark list can never land
last. `try_send` drops the reply on a full TUI channel instead of parking a runtime thread under a
lock `SelectRig` needs to write.

**Edit-preserving merge.** The reply lands a frame or two after the picker opens, and a full apply
overwrites every field. `App::apply_rig_config_update` therefore merges when the picker is visible
and `RigSelectionState::has_operator_edits()` (any field differs from the snapshot taken on open, or
a bookmark sub-overlay is open): `merge_refreshed_ports` replaces the port list, re-finds the
selected and committed ports by name (prepending either if it vanished, as I-2a and PAN-61's I-4
do), replaces bookmarks with the overlay selection clamped, and touches nothing else. It also merges,
open or closed, a reply read before the coordinator handled the operator's latest `SelectRig`: the
relay counts handled `SelectRig`s (bumped under the config write lock when it applies one), the
refresh stamps that count on the reply as `select_seq` under its read lock, and the TUI merges any
reply whose `select_seq` is below `RigSelectionState::submits_sent`. Without it, a refresh read just
before Enter and drained afterwards (after the picker closed, or behind a decode backlog after it
reopened) put the old rig back in the form, and the next Enter re-applied it. Otherwise an untouched
open picker, or a closed one, takes the full apply, so a reopen after a switch the coordinator
refused shows the configured values. `active_field` is never touched.

**Accepted trade-offs.** No "scanning…" marker, no in-picker rescan key and no on-screen error: the
picker opens on the last-known list and is updated in place; Esc then `i` rescans; a failed
enumeration is a warn log and an empty list (the configured port is still offered). If the operator
closes, plugs in and reopens within one enumeration, the reopen is coalesced into the in-flight
refresh and the port shows on the next open. A hung `available_ports()` cannot be cancelled: the
flag stays set and the picker keeps the last-known list, which is the pre-PAN-60 behaviour. Tests:
the six `tui_relay_tests::rig_config_refresh_*` tests, the `app::tests::apply_rig_config_update_*`
merge tests, and `tui_runner::key_tests::rig_picker_reaches_a_port_plugged_in_after_startup` /
`rig_config_refresh_landing_mid_edit_keeps_the_edit` /
`rig_config_refresh_landing_after_{enter,reopen}_keeps_the_submitted_rig`.

## Needed grids and states in DX Hunter (PAN-86, 2026-10-18)

DX Hunter displays `+EM34` for a grid not worked on the **current operating
band**, across modes. It displays `United States - +AR` for a known US
state/territory not worked on **any band or mode**. Both tokens use `+` and the
existing bold needed-DXCC highlight; the glyph also conveys need without color.
Only the state token gets the new Entity-cell highlight. Stale indicators retain
the glyph in muted color, and selection retains reversed/bold styling. Existing
callsign markers and other panels keep their meanings.

Grid display uses the validated, uppercase four-character square in a five-cell
column, retaining the complete locator in the row data. Invalid or missing grids
show `---`. Narrow layouts omit the whole column. Grid need uses the current
operating band even for a network spot from another band; an unknown operating
frequency suppresses the grid indicator.

These are local **worked** indicators, not confirmed WAS credits or award
eligibility. The existing 56 validated state/territory codes remain distinct,
including DC and territories. State knowledge alone does not record a contact.
Historical seeding accumulates every valid US-related contact's state, so a
station moving from AR to CA leaves both worked. The most recent historical
state supplies the station label when no live value is already cached.

The coordinator injects its shared `CachedStationLookup` into the TUI. Before
every frame, the runner scans retained DX rows but performs need lookups only for
rows eligible for display: heard within 180 seconds and not our own callsign.
The derived map uses the current band and memory-only cache lookups. No draw
callback does I/O or retains a lookup lock. Existing rows lose their markers after
a completed contact without another decode or spot; restored band snapshots are
recalculated too.

Grid and state history have independent availability flags. Opening/reopening
history resets them, and each successful query publishes availability after its
additive seed, including an empty log. Loading or failed reads show known values
without claiming they are needed and log the failure through tracing. Unknown
states still have no suffix. A runner without a provider keeps plain state values.

Worked-cache updates retain the existing QSO-completion semantics: they do not
wait for independent ADIF/SQLite writers to succeed. Persisted history determines
status after restart. State learned by the upload subscriber's QRZ enrichment
updates knowledge and worked state for this session only; it does not rewrite the
already-delivered local log events. This feature adds no pre-contact lookup,
state priority bonus, configuration, or remote-protocol field.

## DX Hunter explains its ranking (PAN-94, 2026-10-18)

The Station card adds a `Why:` line, wide DX Hunter panels add a `Why` column,
and `w` opens the focused station's score breakdown. The card lists the tier's
reason, cautions, a portable-suffix hint, rarity, and when the station was heard.
The table omits rarity and heard-time clauses because those have separate columns.
Cautions include an already-worked contact, a failed QSO this session, and limited
or old network reports. They combine both score sources even when the other source
wins the displayed rank.

Portable suffixes are guesses. Every portable hint begins with `maybe` before
POTA/SOTA; activation language appears only in the detail paragraph, which says
it is not a confirmed park or summit activation and that bare callsigns are missed.
There is no new glyph and no activation badge. A grid reason stays hedged unless
PAN-86's prepared history status confirms it. Missing scores and stale rows have
explicit explanations instead of fabricated factors.

The Why column joins last at panel width 89. Narrower panels keep their existing
columns. Hunt reserves six rows for the Station card; Operate retains its existing
share. The card fits whole clauses, ending with an ellipsis when clauses are omitted.
The overlay wraps long lines and scrolls with Up/Down. `w` or Escape closes it;
bare `k` still aborts the selected QSO and Shift+Q still stops transmission.

The detail view lists every input with its source, the actual weights and
within-tier arithmetic, and whether the station relay or TUI scored the row.
The existing Pri column remains available; raw arithmetic lives in the overlay.
Callsign-pinned focus remains stable when a fresh score moves a station in the list.

## Needed entity only from a loaded cqdx.io list (PAN-93, 2026-10-22)

DX Hunter's `+` before a callsign, the station card's `needed` flag and the
remote `DecodedView.needed` mean one thing: the entity matches a prefix in
cqdx.io's most recently loaded needed-entity list. That is the per-band list
for the operating band when cqdx answered for that band, otherwise the
all-bands list. While no list has loaded, no row shows `+` and the card shows
`worked` or `new`. `!` (ATNO) and `▲` (new on this band, from the local log)
are unchanged. The scorer still uses a home/logged-prefix guess while the list
is unknown; see
[the priority-scoring decision](priority-scoring.md#needed-is-a-claim-with-availability-pan-93-2026-10-22).

For a per-band-DXCC-new row, the card's `Why:` line, the DX Hunter Why column
and the overlay's `Why:` line use one of three headlines:

- `needed entity (cqdx list)`: the loaded list names the entity.
- `maybe needed entity (cqdx list changed)`: the row was scored as needed, and
  the list loaded since says it is not. It lasts until the next decode
  re-scores the row.
- `maybe needed entity (cqdx list not loaded)`: no list has loaded, so the
  score used the guess.

The `w` overlay's "needed entity" row shows a value and its source:

| Case | Value | Source |
|---|---|---|
| List loaded | `yes` / `no` | `cqdx needed list, <band or all bands>, <age> old` |
| Row scored before the list changed | what the score used | `scored before the cqdx list changed (now yes)` / `(now no)` |
| No list, guess said needed | `unknown` | `cqdx list not loaded; scored as needed (not a home or logged prefix)` |
| No list, guess said not needed | `unknown` | `cqdx list not loaded; scored as not needed (home or logged prefix)` |

For a station DX Hunter lists, the Why text, its `+` and the station card's
`needed` flag follow the list on the next frame after it loads or changes,
without waiting for another decode. A list that no longer names the entity
also clears `!` and the card's `ATNO★`. A newly listed ATNO's `!` and the
row's score and position in the list change when the station is next decoded
or spotted; the remote `DecodedView.needed` changes at its next decode.
DX Hunter takes that ATNO verdict from the displayed rank, as described in
the PAN-399 section below.

**Strip chips.** `⚠ CQDX NEEDS UNKNOWN` shows while a configured cqdx.io has not
delivered the needed-entity list: an outage, an empty or invalid token, or a
401. `⚠ CQDX GRID NEEDS UNKNOWN` shows when only the needed-grid list failed
with an error other than 404. Both are Warning severity (yellow), acknowledgeable
with `!`, and never change the TX verdict. The Shift+S detail names the clipped
error (at most 160 characters, never the token), then says either "pancetta
keeps retrying." or "Fix [network.cqdx] token and restart pancetta.", and what
is missing until the list loads. One outage gives one chip: when both lists are
unavailable only `⚠ CQDX NEEDS UNKNOWN` shows, and its detail ends with "Needed
grids are unavailable too." The chips clear at the next 2 s snapshot after the
list loads. Their keys carry no error text, so an acknowledgement survives a
changed error and is pruned on recovery; a later outage shows again. There is
no chip when cqdx is not configured, while the first fetch is in flight, or
when cqdx does not offer the needed-grid endpoint (404). Not configuring cqdx
is a choice, not a fault.

**No per-row unknown glyph.** An outage would put the same mark on every row
and say nothing about any one station. The strip chip and the Why text carry
"unknown" instead, as PAN-86 does for unknown grid and state history.

## Key dispatch through the keymap table (PAN-327, 2026-11)

`pancetta-tui/src/keymap.rs`, `pancetta-tui/src/keymap/action.rs`, `pancetta-tui/src/tui_runner.rs`: before this, `KEYBINDINGS` was display data only, and the `docs/KEYBINDINGS.md` drift test never read the handler. PAN-112, PAN-113 and PAN-263 were all handler bugs that test could not see. Now each `KEYBINDINGS` row carries `chords` (scope, `KeyCode`, modifier policy, context condition, `Action`). `keymap::resolve` maps a key event to exactly one `Action`, and `handle_key_event` runs one exhaustive `match action` for the main view and every dialog.

- **Scopes.** `Global` (Shift+Q only) is checked first by `keymap::resolve`, ahead of every dialog chord and text-entry rule. `Scope::of` preserves the legacy precedence for all 15 dialog scopes, including the nested rig bookmark states. `Main` applies when no dialog is open. Dialog-internal keys live in `MODAL_BINDINGS`, and six character-input actions use scope-specific `TextEntry` filters after explicit chords. Help and Health clamp scroll even on swallowed keys, except Shift+Q. Bare `k` in the main view and five read-only overlays shares one abort action and call site.
- **Ownership rule.** A chord belongs to the row whose text describes it. The zoom-clearing Esc belongs to the `z` row ("again/Esc to restore"); the stop-banner Esc belongs to the Esc row.
- **Modifier policies (`keymap::Mods`).** `Any`, `NoCtrlAlt` (Shift allowed, PAN-112) and `Bare` (bare `k`, PAN-21). `Action::starts_tx()` lists the actions that can key the transmitter; `tx_starting_main_chords_refuse_ctrl_and_alt` fails if any Main chord for one of them admits Ctrl or Alt.
- **Context conditions (`keymap::When`).** Branches that used to live inside one arm (Up/Down, Left/Right, Enter, Shift+H, `r`) are separate actions chosen by mutually exclusive conditions, so table order never matters. `no_two_chords_match_the_same_key_in_the_same_context` proves it over every panel, zoom and stop-banner combination and five modifier sets.
- **Tests.** The keymap table tests prove every chord resolves to its own action, every action is reachable, every chord is named by its row's key text, and the only undocumented aliases are `,` `.` `_`. `every_documented_key_fires_its_action_and_no_other` (the ticket's gherkin) presses every chord in its context through the real `handle_key_event` and checks the test-only `TuiRunner::dispatched` log holds exactly that action.
- **Key-effect golden.** `pancetta-tui/tests/fixtures/key_effects.golden` records what every key does (status line, commands sent, App fields changed) in five modifier sets across 36 scenarios: the main view on every panel, zoomed, stopped and TX-disabled, every dialog on a rich fixture, and six empty-dialog cases. The rich fixture includes audio devices, diagnostic events and recent QSOs. It was blessed from the pre-refactor handler at `7053b62` (the harness, `tui_runner/key_effects.rs`, uses only APIs that exist there, so it can be dropped onto that commit to re-check), and the new handler reproduces it byte for byte. Any change to what a key does fails `key_effects_match_golden` until it is re-blessed on purpose with `PANCETTA_BLESS_KEY_EFFECTS=1 cargo test -p pancetta-tui --lib key_effects_match_golden`. The variable is separate from `PANCETTA_REGEN_DOCS`, so regenerating docs never re-blesses key behaviour.

Follow-up candidates, all existing behaviour this refactor keeps exactly: the undocumented `,` `.` `_` aliases; the guard inconsistencies (`G`, `W`, `w` guarded though they cannot key TX; `P`, `M`, `t`, `e`, `F` unguarded); BackTab not clearing zoom while Tab does; Shift+Q matching `Char('Q')` with Caps Lock; compose Enter accepting any modifier; and a command palette built on the structured table.

## Context footer (PAN-388, 2026-11)

`pancetta-tui/src/keymap/hints.rs`, `pancetta-tui/src/ui/mod.rs` (`footer_line`), `pancetta-tui/src/presentation.rs` (`view_name`): the bottom hint row used to be one fixed list, so DX Hunter showed Band Activity's keys and TX Placement advertised `Space:Call` where Space has no station to act on. The row now shows the active view's name, the focused panel's hints, then `v:View`, `?:Help` and `q:Quit`, fitted by `bar_fit` as before (PAN-88).

- **Hint table.** Each `FooterHint` holds the key text, label, optional compact label, `bar_fit` admit and upgrade ranks, and `binds`: the `(KeyCode, KeyModifiers, Action)` each named key must resolve to in the main view. `panel_hints` is an exhaustive `match`, so a new panel cannot compile without a hint set. The table lives beside the keymap rather than as a `KeyBinding` field, because the single `kb` constructor feeds the 47-row, 10-essential and doc-drift guards, and because the row's `action` text is help prose, not something to parse.
- **Hint sets (admit rank).** Band Activity: `Space:Call/Reply` (1, compact `Space:Call`, upgrade 8), `Arrows:TX` (3), `=/-:Band` (5), `g:TX-policy` (2), `d:Audio` (4), `n:Filter` (10, PAN-566). DX Hunter: `Space:Call` (1), `Enter:Details` (2), `W:Watchlist` (3), `L:Lookup` (4), `H:Hound` (6). Callers: `Enter:Reply` (1), `Left/Right:Step` (2), `Space:Call/Reply` (3). QSO Status: `Up/Down:Select` (1), `r:Resend` (2), `k:Abort` (3). TX Placement: `Left/Right:Pick` (1), `Enter:Park` (2), and no Space hint. Every row ends with `v:View` (9), `?:Help` (0) and `q:Quit` (0).
- **View name.** The leftmost segment is pinned at its compact form (`Operate`, `Hunt`, `Run`, `Monitor`) and upgrades to `Operate view` and so on at rank 7 (`VIEW_UPGRADE_RANK`). It is bold in the theme foreground. The title-bar chip is unchanged, so Operate still has no title chip. `v:Operate` was rejected because `key:label` would read as "press v for Operate" while `v` cycles to Hunt.
- **Width trades.** Shifted letters show as bare capitals (`W`, `L`, `H`), the ticket's own wording; the `?` overlay and `docs/KEYBINDINGS.md` keep `Shift+W`. With `Shift+` spelled out the 80-column DX Hunter row needs 91 columns and `L:Lookup` would drop. At 80 columns Band Activity drops `=/-:Band`, already its lowest-ranked hint, to make room for the view name.
- **Enter on DX Hunter opens Why.** The Enter row's `NeitherPanel(Callers, TxPlacement)` compose-hint chord became three `Panel` chords: DX Hunter resolves to `Action::OpenWhy`, Band Activity and QSO Status keep `ComposeHint`. No new `Action` or `When` variant; `OpenWhy` cannot key the transmitter. The key-effect golden changed in exactly the two `*/dx | Enter` lines.
- **Inputs.** The footer reads only `app.active_view` and `app.active_panel`, the same panel `KeyContext::from_app` gives `resolve`. It ignores open dialogs, as the fixed row did; each dialog keeps its own footer inside its frame.
- **Tests.** `every_footer_hint_resolves_to_its_action` checks every bind through `keymap::resolve` on all five panels, zoomed and unzoomed, with and without the stop banner. `footer_hint_key_text_names_its_keys` checks the key text names each bound key (Band Activity's legacy `Arrows` is exempt). `footer_pins_view_help_and_quit_at_every_width` renders widths 80 to 200 for every view and panel.

Out of scope: footers for dialogs and overlays; the command palette; Enter closing the Why overlay; moving TX Placement's and QSO Status's inline key hints into the footer.

## Band Activity filter (PAN-566, 2026-12-22)

`pancetta-tui/src/band_filter.rs`, `pancetta-tui/src/app.rs` (`displayed_messages`, `band_filter_keeps`), `pancetta-tui/src/ui/band_activity.rs`: a busy band can hold 40 or more Band Activity rows, and only Hunt narrowed them (to CQs). The operator now has one display filter.

- **One filter, in `App`, not saved.** A preset (`All`, `Needed`, `NotWorked`, `CqOnly`) plus free text, at most 20 characters. Saved filter sets are out of scope, and `persist_tui_state` saves only the view.
- **Applied in `displayed_messages()`, to the non-directed rows, after Hunt.** The renderer, the cursor, Space and mouse clicks already share that list, so they cannot disagree. Rows directed at us, our own TX rows included, are never hidden.
- **Count.** The label is `<preset> "<text>" <shown>/<total>`, where total is what the panel would show in this view with no filter (all rows in Operate, the CQ-narrowed rows in Hunt). The title is `Band Activity — <label>`, or the label alone when that would reach the scroll counter. The quoted text shows at most 8 characters, then `…`.
- **Needed = the `+`/`!` verdict.** It reads `App::dx_need_flags_shown`, the renderer's accessor, so the count equals the markers on screen, including when this frame's cqdx verdict overrides the stored flags. `band_needed` (`▲`) is not "needed" here. A row with no call identity (`None`, `<...>`) is neither needed nor not worked.
- **Text matches call, grid and entity, never the body.** The body would match the wrong party (`DL1ABC K1ABC -10` is K1ABC's row). A resolved `<K1ABC>` matches as `K1ABC`. The entity comes from the existing `dx_stations` row, an O(1) lookup with no resolve in a frame (PAN-284). Matching is ASCII case-insensitive, so `q` matches a `Q` while Shift+Q stays the emergency stop (PAN-113).
- **Keys.** `n` cycles all → needed → not worked → CQ only, so the headline filter is one press away; `Shift+N` opens the prompt; `Esc` clears preset and text. All three need Band Activity focus; elsewhere `n`/`Shift+N` say `Focus Band Activity (1 or Tab) to filter it`, as `b`/`B` do for the waterfall. Esc clears only when no zoom or stop banner claims it (`When::BandFilterClearable`). `/` was not reused: it is Compose and transmits.
- **Prompt on the bottom border.** `Scope::BandFilterPrompt` is a text-entry scope (non-control characters), so typed letters never reach Main keys. A centred watchlist-sized modal would cover Band Activity's title and rows at 80×24 and hide the live count. Esc restores the text and the cursor's station from when the prompt opened.
- **Cursor.** Every filter mutator ends with `clamp_band_activity_selection`, which follows the pinned station when it stays visible. `prepare_frame` now re-clamps Band Activity after `refresh_dx_need`, as it did for DX Hunter and Callers, because a verdict change can hide the pinned station. `add_decoded_message` bumps the cursor only for a row that lands in the displayed list; this also fixes the same mis-bump for a non-CQ arrival in Hunt.
- **CQ predicate.** `band_filter::is_cq_message` is Hunt's old inline check, extracted unchanged and shared with "CQ only". Its disagreement with the autonomous engine's `"CQ "` check on `CQ7T ...` predates this and stays out of scope.
- **Colour and footer.** The label takes the focused title style when Band Activity is focused and `theme.emphasis` otherwise; no new token. Footer hint `n:Filter` ranks 10, below `v:View`, so the 80 and 100 column footers are unchanged.
- **Goldens.** `key_effects.golden` only gained lines (the `n`/`N` rows and the scenarios `rich/band/filtered` and `rich/band-filter-prompt`). Theme surfaces `panel_band_activity_filtered` and `panel_band_activity_filter_prompt` are new; every existing theme golden is unchanged.

Out of scope: the filter in DX Hunter, Callers or any other panel; saved sets and persistence; continent filters; anything that changes what autonomous mode calls, alerts on, spots, logs or sends over UDP.

## Focus stays on a drawn panel (PAN-419, 2026-11-23)

`pancetta-tui/src/app.rs` (`panel_is_drawn`, `focus_a_drawn_panel`), `pancetta-tui/src/tui_runner.rs` (`focus_jump`): `active_panel` picks the footer hints, the keymap chords and the station Space acts on, so focus on a panel the screen does not show let Monitor advertise QSO Status's `r:Resend | k:Abort` and let Space call from a hidden DX Hunter or Callers list. Tab, Shift+Tab and clicks already kept focus on a drawn panel; `v`/`V`, the jump keys and startup did not.

- **Predicate.** `App::panel_is_drawn(panel)` is true while zoomed (the focused panel fills the screen in any view) and otherwise when `ActivePanel::tab_order(active_view)` contains the panel. `tab_order_matches_rendered_panels_per_view` already pins `tab_order` to `ui::view_rects`, so there is no second per-view table.
- **Landing panel.** `focus_a_drawn_panel` moves an undrawn focus to `tab_order(view)[0]`, the rule Tab already used: Waterfall in Monitor, TX Placement in Hunt and Run. A drawn focus is kept, so QSO Status stays focused from Operate to Hunt to Run. Enter on TX Placement parks the TX offset and never keys the transmitter. It runs after every `cycle_view`, once at the end of `App::new` (a saved Run view no longer starts on the hidden Band Activity), and when zoom clears through `z` or Esc.
- **Jump keys.** `1` to `5` focus their panel only when it is drawn. Otherwise focus stays and the status line reads `<Panel> is not shown in <View> view`, for example `DX Hunter is not shown in Monitor view`. A drawn jump still reads `Panel: <name>`. Switching view on a digit was rejected because it would move the whole layout; a silent no-op was rejected because it gives no reason.
- **Zoom.** While zoomed every panel counts as drawn: `v` keeps the zoomed panel and a jump key focuses its panel in any view, keeping `z` independent of `v`. Focus moves only when zoom clears.
- **Footer unchanged.** The footer keeps reading `active_panel`, so it stays in step with `keymap::resolve` (PAN-388).
- **PAN-389 guard kept.** No key can now leave the waterfall focused off screen, but the `{ } b B` refusal outside Monitor stays as a backstop against a future writer of `active_panel`.
- **Goldens.** Re-blessed with `PANCETTA_BLESS_KEY_EFFECTS=1 cargo test -p pancetta-tui --lib key_effects_match_golden` and `PANCETTA_BLESS_THEME_SNAPSHOTS=1 cargo test -p pancetta-tui --lib theme_snapshots`. `key_effects.golden` changed in 26 lines: the eight `*/waterfall` jumps `2` to `5` became refusals, and 18 `v`/`V` rows gained an `active_panel` move. The theme fixture calls `focus_a_drawn_panel` before drawing a view, so the six Monitor theme goldens now record the focused waterfall and its footer. Because the waterfall names no station, W1AW in Monitor's Band Activity no longer carries the focused-station highlight, which changes row `r22` in the two high-contrast Monitor goldens.

## Per-target upload state in Recent QSOs (PAN-344, 2026-11-11)

Each Recent-QSOs row shows one glyph cell per enabled upload target in
fixed order Q QRZ · C ClubLog · E eQSL · D cqdx.io · L LoTW
(✓ accepted, ~ pending, × rejected, ! failed, ? unknown), with per-target
state and reason on the selected-contact Station card. The card follows the
overlay cursor's QSO UUID, never the live focused station, so an older
contact's results are never attributed to a same-callsign live station.
The completion toast is typed App state ("{call} logged · uploads queued"
until every explicitly accepted target yields "{call} uploaded"); compose
input outranks it and ordinary status text returns on expiry. Acceptance is
only ever an explicit service result — an empty captured target set renders
"uploads off", a missing result renders "?", and colour supplements glyphs.
History is session-only: the coordinator retains the last 100 completion
registrations and the TUI mirrors them; a restart invents no accepted
history.

## Honest QSO values and operator offsets (PAN-354)

Missing QSO reports render as a muted "—" with zero gauge fill. A measured
-50 dB remains a report. QSO Status, DX Hunter, Band Activity and Callers
use `ui::get_snr_color`: below -10 dB is error, -10 through -1 is warning,
and 0 or higher is success. Audio-level colours remain a separate scale.

Operator arrows and offset entry use the allocator default range, 200–2800 Hz.
The modal, validation and opening hint derive their limits from that range.
Nonzero Hold also uses it when creating a manual QSO, including collision
avoidance. Auto and held-zero retain fresh-autonomous bounds of 300–2700 Hz;
active relocation retains its separate 200–2900 Hz policy.

Placement zoom labels real live ownership as Assigned, preserving the full
callsign and keyed star. Quiet was removed because the snapshot has no
per-frequency quiet history. The renderer continues to use allocator snapshots.
Callers draws one outer border and reserves its final inner row for the hint.

Single-QSO detail uses its full layout only when every mandatory section fits,
including the optional queue and combined DX/drift row. Short panels admit
complete lines in this priority: status/callsign, TX, RX, queued parity, control
hint, SNR, NOW, NEXT. Admitted lines retain their normal display order.
The multi-QSO table is unchanged.

The unused public SignalMeter, Modal and SpectrumDisplay widgets were later
removed by PAN-387. They were never an alternate production SNR scale.
Physical tmux and Windows Terminal glyph checks still need operator qualification.

## Space on a network spot QSYs the rig (PAN-287, 2026-11)

`pancetta-tui/src/spot_call.rs`, `pancetta/src/coordinator/spot_call.rs`, `pancetta/src/coordinator/tui_relay.rs`, `pancetta/src/coordinator/qso.rs`: before this, Space on a DX Hunter cluster row called the station at a fixed 1500 Hz on whatever dial the rig was on. The call carried no dial, so a 20M spot pressed while on 40M keyed FT8 on the wrong band.

- **Offset derivation.** No source supplies an explicit audio offset, so `offset = spot RF − standard dial`. It is used when it lies in `ACTIVE_QSO_TX_OFFSET_MIN_HZ..=ACTIVE_QSO_TX_OFFSET_MAX_HZ` (200-2900 Hz); otherwise the spot has no offset and the allocator picks one. The ticket's 14.0746 MHz example derives 600 Hz, not 1210 Hz; tests pin both 14,074,600 → 600 Hz and 14,075,210 → 1210 Hz.
- **One standard dial.** `spot_call::standard_dial(band, mode)` is shared by `apply_band_selection` and the spot resolver: FT8 uses the band table's `ft8_frequency`, FT4 uses `pancetta_core::Band::dial_for(true)`. Band keys and spot QSY land on identical dials. FT2 has no standard dial and is refused.
- **Window check, not the mode label.** The spot RF must lie in `[dial, dial + 3000 Hz]` for the active mode on the band whose range contains it. A spot in the other FT mode's window is refused and points at Shift+M; anything else (CW, SSB) is refused as off the sub-band. The cluster's `"FT8"` label is never trusted.
- **Which rows.** Only DX Hunter rows with no local audio offset and a known `spot_rf_hz` take the new path. Locally heard rows, Callers and Band Activity behave as before, and `CallStation` is untouched.
- **TUI resolves, coordinator admits.** The TUI sends `TuiCommand::CallNetworkSpot { callsign, band, dial_hz, audio_offset_hz }`. The relay checks own call, TX policy, rig route, exchange in progress and keyed state, then QSYs and calls. The TUI switches its band only when the coordinator reports `TuiMessage::SpotQsy`, so a refused or parked call leaves it alone.
- **Exchange blocks a QSY.** A dial-changing spot call is refused while any QSO is in `WaitingForReport`, `SendingReport`, `WaitingForConfirmation`, `SendingConfirmation` or `Contest(ExchangingInfo)`. Our own CQs and unanswered calls are ended by the band change, as a band key ends them. A spot on the current dial is never blocked. The exchange check is a snapshot of the QSO manager taken before `ptt_sync_gate`, not serialized with the QSO task: a partner reply the QSO task applies between that read and the dial store is still torn down. It cannot be reread under the gate, because `apply_tx_offset_switch` takes the manager's `qsos` lock before `ptt_sync_gate`; closing it fully needs the QSO task to arbitrate the QSY.
- **No rig control, no QSY.** Without a Hamlib route the call is refused and names the dial to tune to; calling on the current dial would transmit on the wrong band.
- **Allocator after the QSY.** The relay reads the autonomous operator through `autonomous_operator_watch` (published with `send_replace` on every start and restart) and calls `allocate_smart_frequency_avoiding` after the QSY. Any commanded dial change clears the operator's band-scoped state (`invalidate_band_scoped_state`).
- **Two-sighting reliance.** `StartQso { dx_offset_unknown: true }` opens at the allocator's offset with `partner_freq = Some(tx)`. The existing two-sighting drift confirmation relatches `partner_freq` to wherever the DX answers, and our TX stays put. A stale derived offset costs one extra reply cycle; one off-frequency frame never advances the QSO. The relevance gate is unchanged.
- **Deferral.** While keyed (`ptt_active`, or `gain_tx_gate` bits other than bit 0), the call is parked, latest wins. It is dropped after 30 s, on any operator frequency change or operating-mode switch (its dial was resolved for the old mode), by a newer spot call, or at execution when TX policy no longer allows initiation, an exchange has started, or the rig route is gone. The final keyed recheck and the `SetFrequency` enqueue run under `ptt_sync_gate`, which the TUI's manual PTT toggle (`tui_relay::manual_ptt_toggle`) also holds across its keyed-level read, its last pre-PTT gates and its PTT enqueue; the autonomous operator is never locked under that gate.
- **Parked cross-parity calls.** A band change now drains `pending_manual_calls` and reports each one, so a call queued on the old band never promotes on the new band.
- **A13 (rig data mode).** No `SetMode` is sent from `qsy_send`. Since PAN-276, with `[rig] data_mode` set, the rigctld backend reapplies the configured mode after every commanded frequency change, spot QSY included; unset, the mode is left to the operator.

Follow-up candidates are in `docs/DECISIONS/2026-07-development-phases-and-gaps.md` (PAN-287 entries).

## PAN-351: transient feedback lifetimes

The transient status row holds at most eight entries. Producers supply Info, Warn or Error explicitly. Their lifetimes are five, fifteen and thirty seconds, measured with a monotonic clock. The highest severity wins, then the newest entry. A newer local key echo temporarily covers an older error; a new error supersedes an older echo. Compose retains its live prompt.

Repeated identical entries refresh their deadline. Overflow drops the oldest entry at the lowest severity, so routine updates cannot evict held errors. Idle frames prune expired entries. Error recovery clears matching coded entries, and readiness acknowledgment clears entries linked to the alerts it acknowledges. Transient expiry and eviction never acknowledge readiness alerts or dismiss blockers.

## Band Activity need markers (PAN-350, 2026-11-11)

Band Activity consumes the same prepared entity verdict as DX Hunter, falling
back to stored decode flags when no verdict exists. Both use shared need glyph
and style helpers: ATNO `!` suppresses needed `+` and band-new `▲`; otherwise
`+` precedes `▲`. Band Activity puts these before its directed or engaged
prefix. ATNO is bold magenta and underlined, ahead of worked-before; ordinary
needed is bold error colour, behind worked-before. Own TX, directed and global
focus styles win first; engaged adds green underline and selection retains
black text on accent. Own TX and missing calls have no need markers.

A new-grid `+` appears only when the prepared verdict is true and the decode's
canonical grid matches the current DX row's canonical grid. Historical decodes
retain their grid and band-needed flag. Unknown, invalid, absent or mismatched
grid history adds no marker and triggers no lookup during rendering.

Call and Grid reserve 12 and 5 cells. Full columns require 77 cells including
borders, gaps and selection; widths 64–76 omit Grid and distance, and widths
below 64 also omit DT/DF. Time, SNR, Call and a 20-cell message fit at 51.

## DX Hunter's ! follows the displayed score (PAN-399, 2026-11)

DX Hunter reads `DxStation::ranked_atno()` for its `!` marker. The marker,
Pri and Why therefore use the same scoring call. An unscored row or a rank
without factors falls back to the stored ATNO flag. A frame verdict of not
needed still clears the marker.

A spot merge stores cqdx-only needed and ATNO flags over a decode's
policy-selected flags. Reading the stored ATNO could remove a local ATNO's
`!` while Pri and Why still said all-time new. A later decode could also
overwrite the flag while a higher network ATNO rank remained displayed.
Re-ranking after a worked contact clears `!` when the displayed score
leaves the ATNO tier.

A fresh per-frame ATNO verdict was rejected because it could contradict the
displayed network rank. In plan cases C3 to C5, local worked-unconfirmed
history and cqdx ATNO disagree, or local ATNO and network needed disagree.
The displayed rank decides the ATNO marker in each case. Band Activity and
the station card keep their decode verdicts. Spot scoring and wire fields
are unchanged.

## Redraw cadence and station retention (PAN-319)

The TUI draws an initial frame, then redraws on state changes or a one-second
monotonic clock tick. Message bursts share the 30 FPS ceiling. Input, focus gain
and resize bypass that ceiling. Delayed ticks coalesce. Every frame refreshes
status expiry, display needs and operator-presence state before drawing.
Complete frames, including overlays, use synchronized output with an attempted
end marker and flush even when drawing returns an error. Terminal support is
required for atomic presentation.

Resize records current dimensions and retains logical callsign focus. DX Hunter
formats only the visible range. Rendering and clicks use the same viewport,
computed from the panel rectangle after contest, QRZ-card and zoom layout.
At short Hunt sizes, TX Placement compresses to leave DX Hunter a data row.
Waterfall updates prune stations at the strict 24-hour cutoff and retain state
entries only for normalized surviving callsigns. Watchlist pins remain stored.

## Semantic theme tokens and a high-contrast theme (PAN-387, 2026-11)

`pancetta-tui/src/theme.rs`, `pancetta-config/src/ui.rs`: `[ui] theme` was
accepted but ignored, and every renderer picked its own colours.

- **One meaning, one token (D3).** The nine generic colour methods were removed,
  not kept as shims. Every call site was re-read and mapped to a semantic token
  (`text`, `muted`, `focus`, `warning`, `cq`, `needed`, `own_tx`, `selection`,
  …). A site whose meaning matches no token gets a new token with Dark, Light
  and HighContrast values, never a literal. Only `theme.rs` names a colour;
  `pancetta-tui/tests/theme_invariant.rs` scans `pancetta-tui/src` for
  `Color::` and the other ways to build a colour.
- **Dark keeps today's look.** Dark tokens carry colours only; call sites add
  the modifiers they always added. Two changes: the full-frame `page` also sets
  a white foreground, and overlays that set no background now paint the
  `modal` surface (white on black).
- **Thresholds (D5).** Light reaches 3.0:1 and HighContrast 4.5:1 on every
  glyph cell and token, computed on the xterm default palette. Dark is held to
  its previous output, not to a ratio. Block elements U+2580..U+259F are
  excluded: waterfall swatches and occupancy blocks are colour areas, not text.
  All palettes use the 16 named ANSI colours, so a 16-colour SSH session
  renders every theme.
- **HighContrast rules.** The meaning tokens are pairwise distinct styles;
  alarms (`error`, `needed`, `own_tx`, `chip_blocker`, `verdict_held`,
  `tx_disabled`, `alarm`, `modal_danger`) are bold; `selection` is REVERSED
  with no colours; focus is a filled black-on-light-yellow frame. A focused
  callsign that is also engaged keeps that fill and gains the underline
  (`Theme::engaged_call`), because `engaged`'s light green on light yellow is
  1.28:1. Dark and Light have an unfilled focus and still stack `engaged` on
  it. The snapshot fixture focuses an engaged station so the goldens cover
  that pairing.
- **Waterfall data palette.** The intensity ramp (`waterfall_ramp`) is data,
  the same in every theme, drawn on a black `waterfall_data` panel.
- **Occupancy by enum.** The waterfall occupancy decision is
  `widgets::Occupancy { Clear, OtherParity, OwnParity }`, styled through
  `Theme::occupancy`; the TX-cursor suffix follows the enum, never a colour
  comparison.
- **Config precedence.** `[ui.accessibility] high_contrast = true` wins;
  otherwise `ThemeName::from_label` parses `theme` (trimmed, case-insensitive;
  empty and `default` mean dark). An unknown label starts in dark and adds one
  load warning. `PANCETTA_THEME` still overrides `ui.theme`. A change needs a
  restart. `ThemeName` lives in `pancetta-config` so the config crate can
  validate the label without depending on the TUI.
  `ui.accessibility.high_contrast` left the PAN-303 unread-key waiver list.
- **Dead code deleted.** `pancetta-tui/src/ui/station_info.rs` and the unused
  `SignalMeter`, `Modal` and `SpectrumDisplay` widgets were removed rather than
  themed.
- **Snapshot goldens.** Each theme and surface has a golden under
  `pancetta-tui/tests/fixtures/theme_snapshots/<theme>/<surface>.golden`.
  Text is masked so clocks and counters do not churn them: ASCII digits become
  `#`, `▮`/`▯` become `▪`, and the slot letter is masked. Re-bless with
  `PANCETTA_BLESS_THEME_SNAPSHOTS=1 cargo test -p pancetta-tui --lib theme_snapshots`.
- **Value changes found by the property tests.** The QSO-status slot gauge
  now patches the page background under its label (its filled cells were
  `Reset`, so Dark changes only there). The Band Activity and DX Hunter
  scroll counters on a focused border use `focus` when that token has a
  background (HighContrast's filled frame); Gray on light yellow measured
  1.17:1. No token value changed.
- **Not yet qualified.** Contrast is checked by tests on the xterm default
  palette only; no real terminal has been checked.

## Waterfall palette and gain (PAN-389, 2026-11)

`[ui.waterfall]` sets `palette` (`classic`, `spectrum`, `thermal`, `viridis`)
and `gain_db` (-12 to 12 dB, default 0). The default draws exactly the
earlier grayscale ramp.

Gain is an additive offset on the waterfall's 12 dB colour scale, and
positive brightens: display intensity is `(v + gain_db / 12).clamp(0, 1)`.
In dB a gain is an addition, and adding gain raises the noise floor, so
`gain_db = 6` shows the floor at half scale. The research proposed the
opposite sign; it was rejected because a "gain" that darkens contradicts the
name. The widget's `WATERFALL_DB_SPAN` is pinned to the DSP's
`NOISE_FLOOR_DB_SCALE` by a test.

The same offset applies to every row. The live DSP rows (one per second,
signal above the per-bin median over 12 dB) and the per-decode-window rows
(min/max stretched) share one display, so the dB meaning is exact for live
rows and approximate for window rows. Normalising the two producers was left
out because it touches the autonomous allocator feed and the remote gateway.

Gain and palette are applied at render time only, once per output cell after
the max over bins and compressed rows. The palettes, viridis included, are
arms of the PAN-387 `theme::waterfall_ramp` data palette, the same in every
theme; the widget only adds the gain before calling it. That equals applying them per sample
because the map is monotone. `App::waterfall_data`, which the TX allocator
and the `t` key read, never changes (single-scorer invariant). A change
re-colours the whole history on the next frame.

The waterfall is a focusable panel (`ActivePanel::Waterfall`) in the Monitor
view only. The Monitor Tab order is waterfall, then Band Activity, following
the on-screen top-to-bottom rule. A left click focuses it, and `z` zooms it.

While it is focused, `{`/`}` step the gain by 1 dB and `b`/`B` cycle the
palette. All chords refuse Ctrl and Alt, so Ctrl+B (the tmux prefix) stays
unbound. The same keys in any other panel resolve to a hint action, following
the `HoundFocusHint` precedent, so a press explains itself instead of doing
nothing. No new action starts TX.

Live changes persist through the PAN-270 session-state seam. The TUI applies
the change at once and sends the absolute new value; the coordinator, the
only writer of `session_state.json`, persists it with the running config value
as a per-field baseline and sends no echo. The decode effort needs an echo
because the coordinator owns the decoder budget; the waterfall is rendered
only by the TUI. At the next start a saved value whose baseline differs from
the config is dropped, because the config edit is newer. Palette and gain are
compared separately (gains within 0.001 dB). The new on-disk keys are skipped
when absent, so a file without waterfall choices keeps the PAN-270 format, and
a bad waterfall field is dropped on its own rather than discarding the saved
TX mode and decode effort. The first frame gets its values from the TUI config
the coordinator builds after the startup resolve, so the TUI reads no file.

## TX audio drive (PAN-438)

F7 and F8 send relative 1 dB requests to the station. The TUI does not
predict or persist the result: the coordinator owns the bound drive value and
sends its effective value back to the view. This keeps a TUI attached over an
SSH terminal in step with the audio worker. The Station Health TX meter shows
that setting before any CAT power or ALC text, including when the rig has no
meter. Text-entry dialogs keep their keys; the drive chords belong only to
the main view, Station Health, and Diagnostics.

## WSJT-X decodes are matched by dial (PAN-443, 2026-11)

PAN-435 refused Space and directed replies on a WSJT-X (`EXT`) decode whose
band or mode differed from pancetta's. That missed two cases: two dials on one
band matched (WSJT-X on 14.090, pancetta on 14.074, so Space keyed the audio
offset on the wrong dial), and two identical dials on a band
`pancetta_core::Band` cannot name never matched (4m, 630m, 2200m, custom).
`App::external_origin_refusal` now compares dials.

- **Refuse, never retune.** PAN-435 Option B stays. Retuning to an arbitrary
  WSJT-X dial would need new coordinator work under `ptt_sync_gate`, and
  re-offsetting the call would change the offset the QSO engine tracks. Both
  change what a key press transmits, so neither is built.
- **Dials in whole Hz with 10 Hz slack.** `pancetta_core::types::band::same_dial`
  is the spot-call "already there" rule. The slack absorbs readback rounding
  and stays under the QSO engine's 15 Hz first-contact gate, so an allowed
  call can complete. No band name is needed, which covers custom dials.
  Adding bands to `Band::all()` was rejected: it would still miss custom
  dials and would change the band-plan gate and ADIF band names.
- **Pancetta's dial is the readback when known**, else the operating
  frequency. The readback is where the rig keys. Split is not compared,
  matching native rows.
- **The rig-lag guard stays and sees unnamed bands.** A readback that is a
  band change from the operating frequency
  (`pancetta_core::types::band::is_band_change`, the coordinator's C9 rule)
  refuses, so a band key from 4m to 20m that the rig has not yet followed
  cannot call on the old dial.
- **Wording.** Band names when the refusal is the lag guard or the two bands
  are named and differ, so every PAN-435 cross-band line and key-effects
  golden row is unchanged. Exact dials otherwise (`14.0745 MHz`), so two
  different dials never print alike.
- **The predicates live in `pancetta-core`.** `pancetta-tui` cannot import
  the `pancetta` crate, so `same_dial` and `is_band_change` moved there; the
  coordinator re-uses them, one definition each. New public items only, so
  no `pancetta-core` version bump.
- **Out of scope.** The operating frequency stays stale after a frequency
  modal or front-panel QSY to another band, which already misfires at band
  level. Follow-up ticket: "Operators should be able to answer a same-dial
  WSJT-X decode after a manual QSY to another band, so that the frequency
  modal does not leave Space refusing" (fixed by PAN-475).

## Hound engage on WSJT-X rows follows the dial rule (PAN-429, 2026-11)

PAN-435 and PAN-443 covered Space and directed replies. Shift+H still engaged
an `EXT` or `EX+N` row at WSJT-X's audio offset on pancetta's own dial, even
when WSJT-X heard the Fox on another band.

- **One helper.** Shift+H calls `App::external_row_refusal`, the
  `external_origin_refusal` check for `EXT` and `EX+N` rows, and shows the
  `Can't work …` line Space shows when it refuses a row. Space's DX Hunter
  arm calls the same helper after its `EX+N` spot-call exemption, so Space is
  unchanged.
- **`EX+N` refuses even with a spot dial.** Space on such a row has the
  PAN-287 spot-call QSY. Hound has no spot-call path, and the row's offset
  came from WSJT-X, so engaging at the spot's offset would be new behaviour.
  Pancetta never retunes for Shift+H.
- **`NET` rows are a follow-up.** Shift+H on a `NET` row spotted on another
  band still engages at 1500 Hz on pancetta's dial. That is a network-spot
  gap, not an `EXT` one. Follow-up ticket: "Operators should not engage Hound
  on a network-spotted Fox from another band, so that Shift+H never calls a
  Fox on a dial nobody heard it on".

## The TUI follows a settled rig band (PAN-475, 2026-11)

The TUI follows a cross-band rig readback once no pancetta-commanded QSY is settling. The coordinator and TUI share `FREQ_COMMAND_SETTLE_MS` (3 s). During that window an old-band readback remains lag, so the PAN-443 refusal guard still blocks a call on the old band. Afterward the readback becomes the target dial.

Following the rig updates the band chip and operating frequency without clearing Band Activity, Callers, DX Hunter or the band cache. Clearing them would erase the `EXT` row the operator is trying to answer. Shift+F sets the target dial when Enter sends the CAT command, so an old-band `EXT` row is refused while the rig slews. Spot QSY and band keys stamp the same commanded-dial window. A slow rig that has not moved after 3 s is followed back to its reported band, matching the coordinator's decision. No change is made to the WSJT-X dial guard itself.

Out of scope: changing the WSJT-X dial tolerance, retuning to a WSJT-X decode, clearing live lists on a manual QSY, and a new rig-settle configuration option.

## WSJT-X decodes keep their own state (PAN-434, 2026-11)

PAN-381 split the relay's rank inputs by origin. Three other places still
mixed WSJT-X (`EXT`) decodes with pancetta's own.

- **Grid memory is keyed by origin.** `display_grid` keys its cache
  `(call, band, external)`. A grid-less frame shows only a grid the same
  receiver heard. The WSJT-X grid also stays out of the native score
  (`grid_new_on_band`) and the native rank inputs a QSO outcome rescores.
- **Worked marks follow the row's band.** `App::refresh_local_rank` marks a
  retained line only when its dial is on the DX Hunter row's band
  (`is_band_change`; an unknown dial matches). The row's dial is the latest
  decode of the rescore's origin, the dial the relay scored, so
  `DxRankRefresh` carries no dial. A 20m `EXT` line of a call worked on 20m
  is marked, because worked status belongs to the band, not the receiver.
- **The listener is its own supervised component.**
  `ComponentId::WsjtxDecodeListener` (`DegradeOnly`, no QSO scope) gives the
  listener its own status entry and failure text. Under the shared
  `WsjtxUdp` id a second failure in one pass was never reported, because
  the supervisor keys its status on the id.

PAN-497 adds `GridOrigin` to the DX Hunter row. A native grid-less decode
that upgrades `EXT` or `EX+N` drops a grid last heard by WSJT-X. It keeps a
cqdx.io spot grid, as a `NET` row already did. A WSJT-X grid that replaced a
spot grid is not recovered: the row stores one grid and spot merges do not
refill it.

## The TX badge follows the keyed level (PAN-635, 2026-12)

The title-bar ` TX ` badge (`App::is_transmitting`, also the `--plain` `transmit started`/`transmit ended` lines) used to be set only by the TX worker's best-effort `TxStatus` edges. A manual `p` key-down never lit it, and an edge lost on a full bus queue left it wrong until the next frame. The `p` toggle kept its own on/off flag, flipped whatever the send outcome, so after the 14 s safety watchdog forced a manual key-down off the next press sent PTT-off.

- **One definition of keyed.** `spot_call::keyed_level(ptt_active, gain_tx_gate)` is `ptt_active`, or any bit of `gain_tx_gate` above bit 0; `rig_is_keyed` calls it. The relay's OS thread holds the two `Arc`s, not a `MessageBus`.
- **The watchdog clears bit 1 (D1).** Its success arm in `hamlib.rs`, on both the overdue path and the retry of a rejected unkey, clears bit 1 once the rig acknowledges the unkey, as the command loop's acknowledged PTT-off does. `hamlib::clear_keyed_level_after_forced_unkey` keeps the bit when a key-down was enqueued while the forced `set_ptt(Off)` was in flight (`gain_tx_epoch` moved) or is still mid-enqueue (bits 2+), so the level does not read "not keyed" with that key-down in Hamlib's queue; the command loop re-asserts the bit when it admits it. The checks run inside one compare-and-swap, so the bit is never cleared and then re-set (PR #895 review: a spot-call recheck between the two could enqueue a retune behind the queued key-down). The one gap is an enqueue that runs start to finish between the epoch read and the swap, re-set at once; the watchdog holds `ptt_sync_gate` across the clear when the gate is free (`try_lock`, never awaited, since `retune_for_mode` takes the gate and then the tracker lock the watchdog holds). Without it, the level stayed "keyed" after the watchdog, so the toggle sent PTT-off and spot-call QSY, band hop, remote QSY, mode retune and the gain sweep waited on a rig in receive.
- **The badge reconciles on the relay's 2 s health tick (D3).** `coordinator::tx_indicator::TxIndicator` forwards every edge unchanged (`forward_edge`, from `on_bus`) and, on each `on_health_tick`, sends `TxStatus` with the level when it differs from what the TUI was last told (`publish_tick`). The worker edges stay the fast path; the worker, and `tx_abort_transcripts.golden`, are untouched. The first tick sends "not keyed", which changes nothing on screen.
- **The 1.5 s grace.** The level lags a PTT-off enqueue by the Hamlib round trip (2 to 3 ms on a zero-delay mock), and the worker's stop edge follows its PTT-off enqueue at once. A tick in between would relight the badge, so the tick leaves an edge younger than `TX_EDGE_GRACE` (1.5 s) alone. It is below the 2 s period, so a skipped tick is always followed by one that reconciles; a lost stop edge after a normal frame heals at the first tick. A transmission shorter than 1.5 s whose stop edge is lost heals within two ticks.
- **Stuck PTT.** While a PTT-off is unacknowledged, bit 1 stays set, so the badge relights after the grace. The rig may still be on the air. The readiness strip's `PTT MAY STILL BE KEYED` blocker stays its own, separate signal (I34).
- **`p` toggles from the level (D4).** `tui_relay::manual_ptt_toggle` takes `ptt_sync_gate`, reads `rig_is_keyed`, and sends PTT-off when keyed or runs the last pre-PTT gates and sends PTT-on otherwise. The gate covers the read, the refusal and the enqueue, so the read is atomic with the worker's `ptt_active` store and the PAN-287 rule holds. `manual_ptt_feedback` maps the outcome to an immediate badge edge (sent through the bus to `ComponentId::Tui`, so `TxIndicator` records it) or a Warn status line. The immediate edge matters: with a level-driven toggle, a person who saw no badge for 2 s and pressed again would unkey. With no Hamlib route, a keyed `p` stores the abort for a worker frame and sends nothing (`ManualPttPress::KeyUpNoRig`, no edge and no line), as `PttGuard::release` stands down with `NoRig`. Undelivered PTT-off text is shared with the halt keys (`KEY_UP_NOT_DELIVERED`, PAN-668).
- **`p` during a worker frame aborts it (D5).** When `ptt_active` is set, the toggle stores `abort_current_tx` (the flag `h` sets) before its PTT-off. The worker settles the frame unaired through its existing abort path (I45, I28) instead of playing the rest into a receiving rig and reporting it sent. It does not cancel the QSO or stop CQ.
- **`p` unkeys under TX Disabled (D6).** The TUI refuses `p` under Disabled only while the badge is dark (`!allows_any_tx() && !is_transmitting`). The relay stays the authority: a press it reads as not keyed runs `ptt_on_refusal`, which refuses under Disabled. Key-effects scenario `rich/band/tx-disabled+transmitting` pins it (I36).
- **Over-report cases left as they are.** The teardown fallback PTT-off, a new generation's startup PTT-off and a key-down the command loop discards after its enqueue (data mode not ready, receive-gain transition, restart inhibit) confirm an unkey or drop a key-down without clearing bit 1. Each over-reports "keyed", the safe direction: the badge shows it and the next `p` sends a PTT-off that clears it.
- **No gain-sweep work (D7), no new invariant (D8).** The sweep never keys the rig; the rules relied on are I15, I34 and I38.
- **Tests.** `pancetta/src/coordinator/tx_indicator/tests/tx_indicator_tests.rs` (reconcile, grace, pass-through, one definition of keyed), `pancetta/src/coordinator/tui_relay/tests/manual_ptt_toggle_tests.rs` (the toggle and its feedback), `pancetta/src/coordinator/hamlib/tests/manual_ptt_level_tests.rs` (real Hamlib loop and 14 s watchdog with a mock rig), `pancetta-tui/src/tui_runner/tests/manual_ptt_key_tests.rs`. No harness builds `TuiRelayLoop`, so the logic sits in `TxIndicator` and `manual_ptt_toggle`, tested directly.

## PAN-578 decode clock hint

Live FT8 decodes feed a bounded, five-minute station-median table after the false-positive filter. The decode DT is converted to WSJT-X scale by subtracting the FT8 start offset, plus one symbol for ft8_lib. A warning appears only when SNTP is unavailable and at least eight station medians agree beyond 0.6 s. The clock-fast label includes audio input delay as another cause; early signals say clock slow. Band, mode, audio-device and slot-clock epoch changes clear the table. The hint has no transmit effect. See `pancetta/src/coordinator/decode_clock_hint/tests/` and `pancetta-tui/src/readiness/tests/decode_clock_hint_tests.rs`.

PAN-656 converts FT8 DT only at the decode list, WSJT-X UDP and ALL.TXT outputs, leaving `DecodedMessage.time_offset` unchanged. It distinguishes ft8_lib by missing confidence telemetry unless the A7 native flag is set; the decode list leaves ingested WSJT-X DT untouched. FT4 conversion awaits calibration. See `pancetta/src/coordinator/wsjtx_dt/tests/`.

## Station card heading (PAN-577, 2026-12)

The station card's grid line gains a short-path beam heading so an operator
can point an antenna before calling: `JO31 8301 km 39° · CQ DL1ABC JO31
(-7) 0s`. The relay already computed a WGS84 bearing beside every decode's
distance; only the rendering was missing.

- **One geodesic for distance and heading (D1).** The card renders the
  relay's `DecodedMessageView.bearing`, computed by the same
  `geographiclib` inverse call as the distance printed beside it.
  `pancetta_core::gridsquare::grid_bearing` stays as tested public API
  without a production caller; the two Earth models agree at whole degrees
  (largest measured gap 0.12°).
- **A bare `N°` after the distance, only with a bearing (D2).** A station
  whose newest decode carries no bearing shows nothing, not `---`. The
  heading rides line 2's existing `app.theme.text` span, so no colour or
  style run changes (I37 re-bless only).
- **Round halves away and show 360 as 0 (D3).** `format_heading` rounds to
  the nearest degree with `f64::round` and wraps 360 to `0°`, so
  `EM10mm -> EN10` (359.8163°) shows `0°`, never `360°`. `format_bearing`
  delegates to it, so the two formatters can never disagree. A non-finite
  bearing shows nothing.
- **The placeholder grid counts as unknown (D4).** `relay_station_coords`
  reads `[station] grid_square` through `heard_by::home_grid`, so the
  shipped default `AA00aa` (2.3 km from the South Pole) gives no distance
  and no heading, matching the heard-by view. Distance and heading both
  disappear for such a station, in the card, Band Activity and DX Hunter.
- **Tests.** `pancetta-core/src/gridsquare/tests/bearing_edge_tests.rs`
  (core `grid_bearing` at 0/360 and across the date line),
  `pancetta-tui/src/ui/tests/heading_format_tests.rs`,
  `pancetta-tui/src/ui/station_card/tests/heading_tests.rs` (card level,
  80-column full frames), `pancetta/src/coordinator/tui_relay/tests/heading_tests.rs`
  (relay end to end, placeholder grid). Theme snapshots: the fixture's
  focused W1AW decode carries `FN31`/2472 km/53.8°, re-blessed with
  `PANCETTA_BLESS_THEME_SNAPSHOTS=1` (18 goldens, text rows only).
