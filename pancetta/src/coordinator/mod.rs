//! # Application Coordinator
//!
//! The Application Coordinator is the central orchestrator for the Pancetta application.
//! It manages the lifecycle of all components and coordinates communication between them.
//!
//! ## Architecture
//!
//! The coordinator uses point-to-point crossbeam channels for the core data path:
//!   Audio -> DSP -> FT8 Decoder -> TUI
//!
//! The message bus is retained for control messages and health monitoring.
//!
//! ## WAV Playback Mode
//!
//! When started with `--wav <file>`, the coordinator reads a WAV file, resamples to
//! 12 kHz mono, feeds the samples through the DSP/FT8 pipeline, prints decoded messages,
//! and exits.

mod adif_backup;
mod alerts;
mod audio;
mod audio_recovery;
mod autonomous;
mod band_hop;
mod clock_monitor;
mod config_reload;
mod cqdx;
mod decode_clock_hint;
mod decode_history;
mod desense;
mod dsp;
mod dx_cluster;
mod effort;
mod ft8;
pub mod gain_sweep;
mod gain_sweep_runtime;
mod hamlib;
mod wsjtx_dt;
pub use hamlib::apply_receive_gain_preset;
mod health;
mod heard_by;
mod lotw_activity;
pub(crate) mod mode_dial;
mod n1mm_udp;
mod pipeline;
mod psk_reporter;
mod ptt_line;
pub use ptt_line::{open_serial_rts_port, ptt_route, resolves_to_cat_port, PttRoute, RigctldPtt};
mod qrz_lookup;
mod qso;
mod qso_ended;
mod qso_logged;
mod service_notify;
#[doc(hidden)]
pub use qso::{prepare_local_qso_index, LocalIndex};
mod qso_filter;
mod qso_upload_status;
mod raw_capture;
mod readiness;
pub mod receive_overload;
mod remote_gateway;
mod replay;
mod restart_budget;
pub(crate) mod rig_control_off;
mod session_state;
mod shutdown;
mod slot_clock_driver;
mod spot_call;
pub mod station_agent;
mod swr_guard;
pub mod target_guard;
mod tier;
mod tui_relay;
mod tx;
mod tx_drive;
mod tx_halt;
mod tx_indicator;
mod tx_log;
pub(crate) mod tx_meter;
mod tx_outcome;
pub(crate) mod upload_outbox;
mod util;
mod wav_playback;
pub(crate) mod wsjtx_udp;

pub use tx::{
    coalesce_transmit_requests, coalesce_transmit_requests_with_fox_priority, remote_tx_permitted,
    remote_tx_permitted_for, resolve_required_parity, schedule_tx, tx_band_plan_mute_reason,
    tx_rf_for_gate, tx_signal_span_hz, CoalesceEntry, CoalesceOutcome, TxSchedule,
};

pub use effort::DecodeWindowConfig;
pub use qso::compute_manual_tx_offset;

// PAN-51: the decode-path message classifier. Re-exported so the loopback
// integration test (`pancetta/tests/loopback_qso.rs`) exercises the REAL
// production classification path end-to-end (encode → modulate → decode →
// classify) instead of the raw text parser the coordinator no longer calls
// directly for i3=1/2 frames.
pub use qso::ft8_message_to_qso_type;

// Re-export the C19 config-reload classifier (safe-live vs deferred) and the
// C20 RF-present/no-decode detector so the coordinator-robustness integration
// tests can exercise the real production decision logic. `record_panic`/
// `panic_count` are re-exported for the same reason `main.rs` (the separate
// `pancetta` BIN crate) needs them: a lib crate's private submodules are
// visible to `main.rs` only through a `pub` path, and `mod health` itself
// stays private so nothing else in `health.rs` is exposed beyond what's
// explicitly re-exported here.
pub use health::{
    classify_config_reload, panic_count, record_panic, ConfigReloadApplicability, HealthEdges,
    RfNoDecodeMonitor,
};
// PAN-103: the reload apply-plan built on top of `classify_config_reload`.
pub use config_reload::{ReloadApplyPlan, SecurityConfigDiff, SnapshotAction};

/// Canonical key for the `active_tx_qsos` set: QSO ids are compared
/// case-insensitively (and trimmed) so the producer (QSO component) and
/// consumer (TX worker) never disagree on casing. Centralized here so the
/// insert / remove / membership-test sites can't drift.
pub fn active_tx_qso_key(qso_id: &str) -> String {
    qso_id.trim().to_uppercase()
}

/// Current Unix time in whole milliseconds (0 if the clock is before the
/// epoch, which never happens in practice). Used for the lock-free
/// `last_audio_timestamp` atomic (Pass 1 / A10).
pub(crate) fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Decide whether a `TransmitRequest`/`MultiTransmitRequest` item may be
/// keyed, given its `qso_id` and the current active-QSO set.
///
/// Returns `true` (transmit) when:
///   - the item has no `qso_id` (manual free-text / tune / test-TX — never
///     gated), or
///   - the item's `qso_id` is present in `active` (the QSO is still live, or
///     within its post-completion grace window).
///
/// Returns `false` (drop) only when the item belongs to a QSO that is no
/// longer in the active set — i.e. it was superseded / cancelled / failed /
/// timed out, or its completion grace already elapsed.
pub fn tx_qso_is_live(qso_id: Option<&str>, active: &HashSet<String>) -> bool {
    match qso_id {
        None => true,
        Some(id) => active.contains(&active_tx_qso_key(id)),
    }
}

/// The most recent transmit intent the QSO component has produced for a
/// given QSO, keyed by [`active_tx_qso_key`]. Written by the QSO component
/// each time it forwards a `QsoEvent::MessageToSend` as a `TransmitRequest`;
/// read by the TX worker at key-time so it can "pivot" to the freshest
/// message for the QSO if a newer decode advanced the exchange during the
/// worker's (up to ~30 s) pre-PTT wait. See `latest_tx_intent`.
#[derive(Debug, Clone, PartialEq)]
pub struct LatestTxIntent {
    pub message_text: String,
    pub frequency_offset: f64,
    pub tx_parity: Option<pancetta_core::slot::SlotParity>,
    /// Round-4 review (Codex P1): the intent's own authorization binding,
    /// carried alongside the payload it belongs to. A station-agent action
    /// can rebind an existing LOCAL manual QSO to a remote client and emit
    /// a newer `MessageToSend` while the TX worker sits in Step 4c's
    /// pre-PTT wait for an OLDER, Local frame of the same QSO — without
    /// this, the worker's pivot would swap in the newer REMOTE payload
    /// while keeping the in-flight frame's stale `origin == Local` (and no
    /// client key), skipping the arm gate entirely rather than merely
    /// misattributing it. The TX worker's pivot must replace this
    /// atomically with `message_text`/`frequency_offset`, never adopt the
    /// new payload while keeping the old origin.
    pub origin: crate::message_bus::TxOrigin,
    /// Paired with `origin` — see its doc.
    pub remote_client_key_id: Option<String>,
    /// PAN-183: the intent's ledger attempt, adopted with the payload by a
    /// key-time pivot so the pivoted frame reports its own attempt.
    pub attempt_id: Option<pancetta_qso::TxAttemptId>,
    /// PAN-185: the `TransmitRequest` that carries this payload is confirmed
    /// enqueued on the TX worker's channel. Pivots ignore an intent until it
    /// is.
    pub request_queued: bool,
}

/// PAN-185: settle the intent the QSO forwarder published for `key` once
/// its `TransmitRequest`'s checked send returned. `queued` marks it
/// pivotable; otherwise it is withdrawn. A newer intent that replaced
/// `published` in the meantime is left untouched, and a poisoned lock is
/// skipped like every other writer of the map.
pub(crate) fn settle_tx_intent(
    map: &std::sync::RwLock<HashMap<String, LatestTxIntent>>,
    key: &str,
    published: &LatestTxIntent,
    queued: bool,
) {
    if let Ok(mut m) = map.write() {
        if m.get(key) != Some(published) {
            return;
        }
        if queued {
            if let Some(intent) = m.get_mut(key) {
                intent.request_queued = true;
            }
        } else {
            m.remove(key);
        }
    }
}

/// Smallest offset difference (Hz) [`tx_pivot_target`] treats as a genuine
/// relocation rather than float noise.
///
/// TX offsets are allocated in whole Hz and FT8's tone spacing is 6.25 Hz, so
/// nothing below half a Hz is a real move — but `f64` round-tripping through
/// the QSO engine, the event bus and the intent map can leave two logically
/// identical offsets a few ULPs apart. Comparing them exactly would report an
/// unchanged keep-call re-send as a pivot, needlessly re-modulating it and —
/// worse — planting a [`is_pivot_duplicate`] tombstone that would swallow the
/// next genuinely identical request.
pub const PIVOT_OFFSET_EPSILON_HZ: f64 = 0.5;

/// Decide whether the TX worker should swap the message it is about to key
/// for a fresher one from [`LatestTxIntent`]. Returns `Some(intent)` only
/// when there is a live intent for this `qso_id` that differs from what the
/// worker currently holds in EITHER `message_text` (a genuine ladder advance
/// or content change) or `frequency_offset` — never for an identical
/// keep-call re-send at the same offset, and never for `qso_id == None`
/// (manual / tune / test-TX are never pivoted).
///
/// PAN-72 (Codex round 5 on PR #350, finding 1): the offset is part of the
/// freshness comparison for the same reason it is part of
/// [`is_pivot_duplicate`]'s tombstone identity and
/// `classify_incoming_during_tx`'s duplicate check (PAN-73 rounds 3 and 6) —
/// a frame can advance by MOVING without re-rendering. An adaptive TX-offset
/// switch (`QsoManager::apply_tx_offset_switch`) relocates the QSO and the
/// next rearm then publishes the SAME rendered text at the new
/// `applied_hz`. With a text-only comparison this function returns `None`,
/// so an older request for the QSO still sitting in the worker's (up to
/// ~30 s) pre-PTT wait keys on the pre-switch offset — the very offset the
/// switch existed to leave — even though `latest_tx_intent` already holds
/// the new frequency. That breaks the "every transmitted frame reflects the
/// freshest `MessageToSend` at key-time" invariant, and no amount of
/// receive-side grace (`PRE_SWITCH_OFFSET_GRACE`) makes the transmitted
/// frame itself fresh.
/// Round-5 review (Codex P1, live on commit f1838efb): `current_authorization`,
/// when `Some((origin, client_key_id))`, makes an authorization-ONLY change
/// (identical text and offset, different `origin`/`remote_client_key_id`)
/// count as a pivot too — a rebind commonly resends the EXACT same rendered
/// frame, and a text/offset-only comparison would leave a request already
/// sitting in the worker's pre-PTT wait keyed against its STALE
/// authorization even though `latest_tx_intent` already holds the fresh
/// one. Both production callers pass `Some`: single-TX Step 4c and, since
/// PAN-136, [`pivot_bundle_items`] (each `TransmitRequestItem` now carries
/// its own binding). `None` keeps the original text/offset-only comparison
/// for callers with no binding to compare (today only the
/// `coord_robustness` tests); passing a bundle-level binding instead of the
/// item's own would manufacture spurious pivots (a `Local` item in a
/// `Remote` bundle would never match its own `Local` intent).
/// PAN-185: an intent whose `request_queued` is false is ignored, so a pivot
/// only ever targets a payload whose producing request the TX worker will
/// see (and which then reports its own outcome if the pivot is refused).
pub fn tx_pivot_target(
    qso_id: Option<&str>,
    current_text: &str,
    current_frequency_offset: f64,
    current_authorization: Option<(crate::message_bus::TxOrigin, Option<&str>)>,
    latest: &HashMap<String, LatestTxIntent>,
) -> Option<LatestTxIntent> {
    let id = qso_id?;
    let intent = latest
        .get(&active_tx_qso_key(id))
        .filter(|i| i.request_queued)?;
    let same_text = intent.message_text == current_text;
    let same_offset =
        (intent.frequency_offset - current_frequency_offset).abs() < PIVOT_OFFSET_EPSILON_HZ;
    let same_authorization = match current_authorization {
        Some((current_origin, current_client_key_id)) => {
            intent.origin == current_origin
                && intent.remote_client_key_id.as_deref() == current_client_key_id
        }
        None => true,
    };
    if same_text && same_offset && same_authorization {
        None
    } else {
        Some(intent.clone())
    }
}

/// Pivot consume-once tombstone check (double-PTT fix,
/// docs/qso-tx-deep-review-2026-07-18.md).
///
/// The TX worker's Step-4c late pivot (`tx.rs`) swaps the in-flight frame's
/// text for a fresher [`LatestTxIntent`] and keys PTT with the swapped text —
/// but the newer `MessageToSend` that produced that fresher intent ALSO
/// already enqueued its own separate `TransmitRequest`, which is still
/// sitting behind the pivoted one in the worker's channel. When the worker
/// later dequeues that second request, it is a stale duplicate of a frame
/// that was **already physically transmitted** via the pivot: same qso_id,
/// same text. This predicate lets the worker recognize and drop that
/// duplicate instead of keying PTT a second time for the same message.
///
/// The worker records `(qso_key -> (text, frequency_offset))` in its own
/// `pivoted_once` map every time Step 4c successfully pivots (see `tx.rs`);
/// this function is the pure membership check against that map. Returns
/// `false` for `qso_id == None` (manual / tune / test-TX are never pivoted,
/// so this never applies to them) and for any request whose text OR
/// frequency does not exactly match the recorded pivot (a genuinely new /
/// different message — including a same-text stuck-DX frequency hop — is
/// never suppressed).
///
/// PAN-73 round 6 (Codex): frequency is part of the tombstone identity for
/// the same reason `classify_incoming_during_tx`'s same-QSO duplicate check
/// is (see that function's doc comment) — a stuck-DX retry that keeps the
/// rendered text but hops to a new offset must not be swallowed here as the
/// stale old-offset request, or the transmission stays on the collision
/// frequency the hop was trying to avoid. Text-only comparison would match
/// this hop and drop it before `classify_incoming_during_tx`'s OWN
/// frequency-aware comparison is ever reached (this check runs first).
pub fn is_pivot_duplicate(
    qso_id: Option<&str>,
    text: &str,
    frequency_offset: f64,
    pivoted_once: &HashMap<String, (String, f64)>,
) -> bool {
    let Some(id) = qso_id else {
        return false;
    };
    match pivoted_once.get(&active_tx_qso_key(id)) {
        Some((pivoted_text, pivoted_freq)) => {
            pivoted_text == text && *pivoted_freq == frequency_offset
        }
        None => false,
    }
}

/// Bundle-arm analogue of [`tx_pivot_target`] (double-PTT fix,
/// docs/qso-tx-deep-review-2026-07-18.md).
///
/// The single-TX arm's Step 4c late pivot swaps ONE in-flight frame's text
/// for a fresher [`LatestTxIntent`] at key-time. The multi-TX arm has no
/// equivalent: a bundle's items are encoded once (Step 1) and, absent this
/// function, transmitted verbatim even if one of them advances (e.g. the DX
/// sends RR73 and the QSO emits its closing 73) while its frame sits bundled
/// alongside a different concurrent QSO during the pre-PTT wait. This walks
/// every item in a bundle and applies the same "differs → pivot" rule
/// [`tx_pivot_target`] uses, per item, instead of for a single frame.
///
/// For each item with `qso_id: Some(id)`: if `latest` has an entry for
/// [`active_tx_qso_key`]`(id)` whose `message_text` OR `frequency_offset`
/// differs from the item's current pair (PAN-72 round 5 — see
/// [`tx_pivot_target`] for why an offset-only change is a genuine advance),
/// the item's `message_text` AND `frequency_offset`
/// are replaced with the intent's values, and `(active_tx_qso_key(id),
/// new_text, new_frequency_offset)` is recorded in the returned pivot list
/// — PAN-73 round 6 (Codex): the frequency is part of the pivot's identity,
/// same as `is_pivot_duplicate`'s tombstone comparison this list feeds, so a
/// same-text stuck-DX frequency hop can't be mistaken for the pivoted
/// content. An item with `qso_id: None` (manual / tune / test-TX), an item
/// whose intent text AND offset both MATCH its current pair (not a genuine
/// advance), or an item with no intent entry at all passes through completely
/// unchanged and is never reported as a pivot — mirroring `tx_pivot_target`'s
/// exact "differs → `Some`" semantics.
///
/// PAN-136: each item's own `origin`/`remote_client_key_id` is compared too,
/// exactly like single-TX Step 4c, so an authorization-ONLY rebind (identical
/// text and offset, different binding) is a pivot as well (round-5 semantics,
/// see [`tx_pivot_target`]) and plants the same consume-once tombstone. On a
/// pivot the binding is replaced ATOMICALLY with the payload (round-4
/// semantics, see [`LatestTxIntent`]), never left stale. The bundle-level
/// gate binding is then re-folded by the TX worker's Step 4b-rebind (see
/// [`bundle_identity_conflict_mask`] and [`fold_bundle_identity`]).
///
/// Returns `(all_items_with_pivots_applied, list_of_what_was_pivoted)`.
pub fn pivot_bundle_items(
    items: Vec<crate::message_bus::TransmitRequestItem>,
    latest: &HashMap<String, LatestTxIntent>,
) -> (
    Vec<crate::message_bus::TransmitRequestItem>,
    Vec<(String, String, f64)>,
) {
    let mut pivots = Vec::new();
    let pivoted_items = items
        .into_iter()
        .map(|mut item| {
            if let Some(intent) = tx_pivot_target(
                item.qso_id.as_deref(),
                &item.message_text,
                item.frequency_offset,
                // PAN-136: the item's own binding, exactly like single-TX
                // Step 4c — an authorization-only rebind is a pivot too.
                Some((item.origin, item.remote_client_key_id.as_deref())),
                latest,
            ) {
                // `tx_pivot_target` only returns `Some` when `qso_id` is
                // `Some`, so this unwrap is safe.
                let key = active_tx_qso_key(
                    item.qso_id
                        .as_deref()
                        .expect("tx_pivot_target returned Some(_) only for a Some(qso_id) item"),
                );
                item.message_text = intent.message_text;
                item.frequency_offset = intent.frequency_offset;
                // Round-4 semantics (see `LatestTxIntent`): the binding is
                // replaced ATOMICALLY with the payload, never left stale.
                item.origin = intent.origin;
                item.remote_client_key_id = intent.remote_client_key_id;
                // PAN-183: the item now keys the intent's attempt.
                item.attempt_id = intent.attempt_id;
                pivots.push((key, item.message_text.clone(), item.frequency_offset));
            }
            item
        })
        .collect();
    (pivoted_items, pivots)
}

/// PAN-136: the binding a multi-TX bundle is gated under, folded from its
/// items' own bindings. Any `Remote` item makes the bundle `Remote` (the arm
/// gate covers the whole summed waveform; fail-safe), and the client key is
/// the first `Remote` item's that has one. This is the coalescer's original
/// fold, shared so the coalescer and the TX worker's post-pivot re-fold cannot
/// drift. It does not detect conflicting bindings; callers remove those first
/// (the coalescer's arm/channel partitions, or [`bundle_identity_conflict_mask`]).
pub fn fold_bundle_identity<'a>(
    items: impl IntoIterator<Item = &'a crate::message_bus::TransmitRequestItem>,
) -> (crate::message_bus::TxOrigin, Option<String>) {
    let remote: Vec<&crate::message_bus::TransmitRequestItem> = items
        .into_iter()
        .filter(|it| it.origin == crate::message_bus::TxOrigin::Remote)
        .collect();
    if remote.is_empty() {
        return (crate::message_bus::TxOrigin::Local, None);
    }
    (
        crate::message_bus::TxOrigin::Remote,
        remote.iter().find_map(|it| it.remote_client_key_id.clone()),
    )
}

/// PAN-136: whether two bindings may not share one bundle-level gate. Both
/// `Remote` and bound differently: two station-agent clients, or the WSJT-X
/// UDP channel (`None`) against a station-agent client (PAN-98, independent
/// consent). `Local` never conflicts.
pub fn remote_identities_conflict(
    a: (crate::message_bus::TxOrigin, Option<&str>),
    b: (crate::message_bus::TxOrigin, Option<&str>),
) -> bool {
    a.0 == crate::message_bus::TxOrigin::Remote
        && b.0 == crate::message_bus::TxOrigin::Remote
        && a.1 != b.1
}

/// PAN-136: after a key-time bundle pivot, which live items must be held out
/// of this bundle because their (possibly just re-bound) remote binding
/// conflicts with the bundle's anchor binding. The anchor is `admitted` — the
/// binding the bundle was dequeued with, which the coalescer checked against
/// one arm snapshot — when a live item still carries it; otherwise the first
/// live `Remote` item in bundle order (the coalescer's own "keep the first
/// remote channel" rule). Preferring the admitted binding means a peer that
/// re-binds one QSO cannot displace frames the arm already admitted. A held
/// item's own fresh request is still queued, so it gets full per-entry
/// admission next cycle. Not-live items are never flagged and never anchor;
/// `Local` items never conflict.
pub fn bundle_identity_conflict_mask(
    items: &[crate::message_bus::TransmitRequestItem],
    live: &[bool],
    admitted: (crate::message_bus::TxOrigin, Option<&str>),
) -> Vec<bool> {
    let remote = crate::message_bus::TxOrigin::Remote;
    let live_remote = || {
        items
            .iter()
            .zip(live)
            .filter(move |(it, &l)| l && it.origin == remote)
            .map(|(it, _)| (it.origin, it.remote_client_key_id.as_deref()))
    };
    let anchor = if admitted.0 == remote && live_remote().any(|b| b == admitted) {
        Some(admitted)
    } else {
        live_remote().next()
    };
    items
        .iter()
        .zip(live)
        .map(|(it, &l)| {
            l && anchor.is_some_and(|a| {
                remote_identities_conflict(a, (it.origin, it.remote_client_key_id.as_deref()))
            })
        })
        .collect()
}

// PAN-443: the band-change predicate lives in `pancetta-core` so the TUI
// shares it; re-exported so every coordinator caller keeps its path.
pub use pancetta_core::types::band::{is_band_change, BAND_CHANGE_HZ_THRESHOLD};

/// PAN-69: true when a decode's own captured dial is on a different ham
/// band than the band pancetta currently believes it's on — the decode's
/// audio window closed before a since-happened band switch (C9), but real
/// CPU-bound decode work let it finish and reach the bus after that
/// switch. Reuses [`is_band_change`] so this agrees exactly with whatever
/// C9 would (or did) tear a QSO down for.
///
/// Fails open, matching [`is_band_change`]'s and PAN-146's
/// `DxParityContext::observed_in`'s convention: an unknown captured dial
/// (`None`/`Some(0)`, the DSP "not yet established" sentinel) or an
/// unknown live dial (`0`, no rig / pre-first-CAT-read) never counts as
/// stale — both sides are guarded explicitly here because
/// `is_band_change`'s own `old_hz == 0` guard covers only one argument.
pub fn is_stale_band_decode(captured_dial_hz: Option<u64>, live_dial_hz: u64) -> bool {
    match captured_dial_hz {
        Some(hz) if hz != 0 && live_dial_hz != 0 => is_band_change(hz, live_dial_hz),
        _ => false,
    }
}

// Shared with the TUI rig-band follower (PAN-475).
pub use pancetta_core::types::band::FREQ_COMMAND_SETTLE_MS;

/// Decide whether a band change the **dial-poll loop** just observed
/// (`last_seen_hz` → `polled_hz`) is attributable to a frequency change
/// **pancetta itself commanded**, and therefore must NOT be torn down again by
/// the poll loop (the TUI / autonomous site already fired the `BandChanged`
/// teardown).
///
/// `last_command` is the coordinator's `last_freq_command` anchor: the
/// `(target_hz, issued_at)` of the most recent pancetta-initiated
/// `SetFrequency`, or `None` if pancetta has never commanded a change.
///
/// Returns `true` (suppress the poll teardown) when EITHER:
///   - the polled frequency has reached the commanded frequency's band — the
///     rig settled onto what pancetta asked for (the common, post-settle case);
///     or
///   - the command was issued within [`FREQ_COMMAND_SETTLE_MS`] — the rig is
///     still slewing and the poll may be reading a transient old frequency.
///
/// Returns `false` (the poll loop should treat it as a real operator dial move
/// and fire the teardown) when there is no recent command that can explain the
/// observed band — i.e. the operator turned the rig's dial directly.
pub fn band_change_attributable_to_command(
    polled_hz: u64,
    last_command: Option<(u64, Instant)>,
    now: Instant,
) -> bool {
    let Some((commanded_hz, issued_at)) = last_command else {
        // pancetta never commanded a change → this can only be the operator.
        return false;
    };
    // Still within the post-command settle window: the rig may be slewing and
    // the poll may read a transient stale frequency — suppress.
    if now.duration_since(issued_at) < Duration::from_millis(FREQ_COMMAND_SETTLE_MS) {
        return true;
    }
    // Settled: suppress only if the rig actually reached the commanded band
    // (so the poll reading the commanded frequency back doesn't double-fire).
    // A genuine later operator move to a *different* band is NOT suppressed.
    !is_band_change(commanded_hz, polled_hz)
}

/// Lead-in (seconds) before the UTC slot boundary at which the live decode
/// window starts. The DSP pipeline slices the emitted window so that sample 0
/// corresponds to `slot_boundary − WINDOW_LEAD_SECS`, and the FT8 pipeline
/// subtracts this same lead from every decoded message's `time_offset` so the
/// reported DT is boundary-relative (≈0 for a station transmitting on the
/// boundary). The lead-in gives a small margin for stations that start a touch
/// early (FT8 DT can be slightly negative) and absorbs emit-trigger jitter.
/// Shared between `dsp.rs` (window slice anchor) and `ft8.rs` (DT correction)
/// so the two halves of the fix can never drift apart.
pub(crate) const WINDOW_LEAD_SECS: f64 = 0.5;

/// Task W5.3 (decoder-tp-sensitivity plan) [A/B]: widened lead-in used when
/// `[decoder].extended_capture_window_enabled` is on. Reaches a structural
/// negative-DT floor of about `-(EXTENDED_WINDOW_LEAD_SECS + 0.16 s)` ≈
/// -1.16 s (the 0.16 s is `pancetta_ft8::decoder`'s fixed
/// `SLIDING_FRAME_LOOKBACK_STEPS` frame-centering correction), comfortably
/// past the -1.0 s target dt range and the -0.8 s empirical test case
/// (2026-07-09 investigation: default 0.5 s lead reaches only to about
/// -0.66 s in practice, confirmed by a synthetic-signal probe). See
/// [`resolve_window_lead_secs`] and `pancetta_config::DecoderConfig::
/// extended_capture_window_enabled`'s doc comment for the full rationale
/// (including why the trailing/positive-dt edge is deliberately untouched).
pub(crate) const EXTENDED_WINDOW_LEAD_SECS: f64 = 1.0;

/// Resolve the effective window lead-in (seconds) honoring the Task W5.3
/// config flag. Both `dsp.rs` (window slice anchor) and `ft8.rs` (DT
/// correction) call this at their respective thread-spawn config reads so
/// the two halves can never drift apart — mirroring the invariant already
/// documented on [`WINDOW_LEAD_SECS`] itself. Default (flag off) returns the
/// original constant unchanged, so behavior is byte-identical unless the
/// operator opts in.
pub(crate) fn resolve_window_lead_secs(decoder_cfg: &pancetta_config::DecoderConfig) -> f64 {
    if decoder_cfg.extended_capture_window_enabled {
        EXTENDED_WINDOW_LEAD_SECS
    } else {
        WINDOW_LEAD_SECS
    }
}

/// The single 12 kHz sample rate the decode/DSP path is anchored to. The DSP
/// thread decimates the incoming audio to this rate before windowing; all
/// derived sample counts (`DspTiming`) are expressed at this rate.
pub(crate) const FT8_SAMPLE_RATE: usize = 12000;

/// Record a split change in the coordinator's shared split-TX dial atomic
/// (0 = simplex) and return the stored value. The TX band-plan gate
/// (`tx::tx_rf_for_gate`, which resolves split-vs-RX-dial from this atomic)
/// reads it. Called only by [`forward_split_change`], after Hamlib's channel
/// has accepted the `RigControlMessage::SetSplit` (PAN-209), so the gate
/// never checks a split the rig was never sent. Clearing split
/// (`enabled = false`) stores 0 regardless of `tx_frequency`.
fn record_split_state(
    split_tx_frequency_hz: &std::sync::atomic::AtomicU64,
    enabled: bool,
    tx_frequency: u64,
) -> u64 {
    let store = if enabled { tx_frequency } else { 0 };
    split_tx_frequency_hz.store(store, std::sync::atomic::Ordering::Relaxed);
    store
}

/// PAN-209: forward a split change to Hamlib with checked, bounded-retry
/// delivery and record it in the shared split atomic only once enqueued.
/// Returns the value the atomic now holds, for the caller's split-chip echo
/// (the kept split when the change never reached the rig).
pub(crate) async fn forward_split_change(
    bus: &MessageBus,
    source: ComponentId,
    split_tx_frequency_hz: &std::sync::atomic::AtomicU64,
    enabled: bool,
    tx_frequency: u64,
) -> u64 {
    forward_split_change_checked(bus, source, split_tx_frequency_hz, enabled, tx_frequency)
        .await
        .1
}

/// [`forward_split_change`] with the delivery verdict exposed for callers
/// that act on whether the rig path accepted the change (the station
/// agent's PAN-614 audit record names only a delivered split change).
/// Returns `(delivered, stored)`: whether Hamlib's channel accepted the
/// `SetSplit` — which is exactly when the shared atomic was updated — and
/// the value the atomic now holds.
///
/// Hamlib applies its channel in order, so a PTT-on that passes the band
/// gate after the record lands behind this SetSplit. No await separates
/// the enqueue from the record, but they are not atomic to the gate: a
/// gate check in between reads the split the rig is about to leave. That
/// check's PTT-on then queues behind this SetSplit (the TX worker's own
/// check-to-enqueue window). If this thread stalls until Hamlib has
/// applied the change and released its in-flight mute, the PTT-on keys
/// right after the switch. Both are accepted (PAN-216). A change dropped on
/// every attempt never reached the rig: the atomic keeps the split the rig
/// still transmits on.
pub(crate) async fn forward_split_change_checked(
    bus: &MessageBus,
    source: ComponentId,
    split_tx_frequency_hz: &std::sync::atomic::AtomicU64,
    enabled: bool,
    tx_frequency: u64,
) -> (bool, u64) {
    // PAN-206: retain this owner through enqueue + record, and a second
    // owner on the message through CAT application / pending retries. Polling
    // must not replace a requested split with the rig's not-yet-applied state.
    let observation_guard = bus.split_observation_fence.begin_command();
    let make = || {
        let mut message = ComponentMessage::new(
            source,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetSplit {
                enabled,
                tx_frequency,
            }),
            Instant::now(),
        );
        message.split_observation_guard = Some(observation_guard.clone());
        message
    };
    match bus
        .send_message_retrying(make, &tx::SAFETY_SEND_RETRY_DELAYS)
        .await
    {
        Ok(true) => (
            true,
            record_split_state(split_tx_frequency_hz, enabled, tx_frequency),
        ),
        Ok(false) | Err(_) => {
            let kept = split_tx_frequency_hz.load(std::sync::atomic::Ordering::Relaxed);
            error!(
                target: "rig.split",
                "SetSplit enabled={enabled} tx={tx_frequency} Hz not delivered to Hamlib after {} attempts; TX band check keeps split TX {kept} Hz (0 = simplex)",
                tx::SAFETY_SEND_RETRY_DELAYS.len() + 1
            );
            let text = if kept == 0 {
                "Split change not delivered to the rig; TX band check still uses the RX dial (simplex)"
                    .to_string()
            } else {
                format!(
                    "Split change not delivered to the rig; TX band check still uses split TX {:.3} MHz",
                    kept as f64 / 1e6
                )
            };
            tx::emit_diagnostic_full(
                bus,
                source,
                "rig.split",
                pancetta_core::DiagnosticLevel::Error,
                text,
                None,
                None,
            )
            .await;
            (false, kept)
        }
    }
}

/// Select the next runtime mode supported by this binary.
fn next_operating_mode(mode: pancetta_config::OperatingMode) -> pancetta_config::OperatingMode {
    let next = mode.cycle();
    #[cfg(not(feature = "ft2"))]
    if next == pancetta_config::OperatingMode::Ft2 {
        return next.cycle();
    }
    next
}

/// Map the config-local [`pancetta_config::OperatingMode`] to a concrete
/// [`pancetta_ft8::Protocol`]. The config crate intentionally does not depend
/// on `pancetta-ft8`, so the coordinator owns this mapping. Derived once at
/// startup from `rig_config.operating_mode()`. `pub` so the `coord_sim`
/// fixture resolves its band-plan gate's signal span the same way.
pub fn protocol_from_mode(mode: pancetta_config::OperatingMode) -> pancetta_ft8::Protocol {
    match mode {
        pancetta_config::OperatingMode::Ft8 => pancetta_ft8::Protocol::Ft8,
        pancetta_config::OperatingMode::Ft4 => pancetta_ft8::Protocol::Ft4,
        // FT2 is feature-gated in pancetta-ft8 behind `ft2`. When the feature
        // is off, fall back to FT8 timing (the only mode actually wired); the
        // config validator already accepts "FT2", so this keeps a stray FT2
        // config from panicking on a host built without the feature.
        #[cfg(feature = "ft2")]
        pancetta_config::OperatingMode::Ft2 => pancetta_ft8::Protocol::Ft2,
        #[cfg(not(feature = "ft2"))]
        pancetta_config::OperatingMode::Ft2 => pancetta_ft8::Protocol::Ft8,
    }
}

/// Canonical ADIF/display mode string for the station-wide
/// [`pancetta_config::OperatingMode`]. Stamped into [`QsoMetadata::mode`]
/// (→ ADIF `MODE`) and the TUI decode view. Derived once at startup from
/// `rig_config.operating_mode()`; defaults to `"FT8"` on parse error.
pub(crate) fn mode_str(mode: pancetta_config::OperatingMode) -> &'static str {
    match mode {
        pancetta_config::OperatingMode::Ft8 => "FT8",
        pancetta_config::OperatingMode::Ft4 => "FT4",
        pancetta_config::OperatingMode::Ft2 => "FT2",
    }
}

/// Error returned by [`try_switch_operating_mode`] when a runtime mode
/// switch (operator Shift+M) cannot be applied. `pub` (not `pub(crate)`) so
/// `pancetta/tests/coord_sim.rs` can assert on it directly — mirrors the
/// existing precedent of `tx_qso_is_live`/`coalesce_transmit_requests` being
/// `pub` specifically for coord_sim testability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeSwitchError {
    /// `N` QSO(s) are currently non-terminal; switching mid-exchange would
    /// leave DSP/decode/TX disagreeing about the active protocol for an
    /// in-flight QSO. The operator retries once clear.
    QsosActive(usize),
    /// The shared `Ft8Config` lock was unavailable (contended or poisoned).
    /// Fails CLOSED — better to refuse the switch than leave DSP and decode
    /// disagreeing about frame geometry.
    ConfigLockBusy,
    /// The `active_tx_qsos` lock was poisoned (some other thread panicked
    /// while holding it), so it could not even be read to determine whether
    /// any QSO is active. Distinct from [`Self::QsosActive`], which means the
    /// set WAS read successfully and found non-empty. Fails CLOSED — the
    /// switch is refused either way, but this variant avoids reporting a
    /// bogus `usize::MAX` QSO count to the operator.
    QsoSetUnavailable,
}

/// Attempt a runtime FT8/FT4/FT2 mode switch (operator Shift+M).
///
/// Gated on `active_tx_qsos` being empty: holds the **synchronous**
/// `std::sync::RwLock` read guard for the ENTIRE critical section below (no
/// `.await` anywhere in this function — it does not need to be `async`).
/// Any concurrent registration of an already-created QSO needs a WRITE lock
/// on that same set, so it blocks until this function returns (or never
/// starts if the initial check already sees a non-empty set). This mirrors
/// the auto-repark feature's documented "zero `.await` between the live-QSO
/// check and the write" invariant (`coordinator/autonomous.rs`). It is
/// **not** airtight end-to-end: registration happens asynchronously,
/// slightly after a QSO is actually created (e.g. autonomous
/// `respond_to_cq`, always-answer-callers), so a QSO still being *created*
/// concurrently with a switch — and not yet inserted into this set — can
/// slip through and run under the new mode's timing. Narrow, low-severity
/// residual window; not a full closure of the race.
///
/// Ordering: the fallible step (`decode_window.try_write()`) happens BEFORE any
/// atomic store, so a failure here leaves every consumer (DSP, decode, TX,
/// QSO) seeing the OLD mode consistently — never a torn state where some
/// consumers see new atomics but the decoder config is still old.
#[allow(clippy::too_many_arguments)] // Keep mode-switch state explicit so the synchronous safety critical section remains unchanged.
pub fn try_switch_operating_mode(
    new_mode: pancetta_config::OperatingMode,
    active_tx_qsos: &std::sync::Arc<std::sync::RwLock<std::collections::HashSet<String>>>,
    decode_window: &std::sync::Arc<tokio::sync::RwLock<DecodeWindowConfig>>,
    active_protocol_mode: &std::sync::Arc<std::sync::atomic::AtomicU8>,
    active_slot_ns: &std::sync::Arc<std::sync::atomic::AtomicI64>,
    active_decode_phase_ns: &std::sync::Arc<std::sync::atomic::AtomicI64>,
    // PAN-157 round 3 review finding: a protocol switch while already
    // on `Max` must re-evaluate the FT8-only multipass override under the
    // new protocol, using the CURRENT effort/tier atomics —
    // `DecodeWindowConfig::switch_protocol` does it against the budget
    // already published, which a mode switch never changes.
    current_decode_effort: &std::sync::Arc<std::sync::atomic::AtomicU8>,
    resolved_hardware_tier: &std::sync::Arc<std::sync::atomic::AtomicU8>,
) -> Result<(), ModeSwitchError> {
    use std::sync::atomic::Ordering;

    let active_guard = active_tx_qsos
        .read()
        .map_err(|_| ModeSwitchError::QsoSetUnavailable)?;
    if !active_guard.is_empty() {
        return Err(ModeSwitchError::QsosActive(active_guard.len()));
    }

    let new_protocol = protocol_from_mode(new_mode);
    let mut window_guard = decode_window
        .try_write()
        .map_err(|_| ModeSwitchError::ConfigLockBusy)?;
    let effort =
        pancetta_config::DecodeEffort::from_u8(current_decode_effort.load(Ordering::Acquire));
    let tier = pancetta_ft8::tier_probe::HardwareTier::from_u8(
        resolved_hardware_tier.load(Ordering::Acquire),
    );
    window_guard.switch_protocol(new_protocol, effort, tier);
    drop(window_guard);

    let timing = derive_dsp_timing(&pancetta_ft8::ProtocolParams::from_protocol(new_protocol));
    let decode_phase_ns = timing.decode_phase.as_nanos_i64().unwrap_or(13_000_000_000);
    active_slot_ns.store(timing.slot_ns, Ordering::Relaxed);
    active_decode_phase_ns.store(decode_phase_ns, Ordering::Relaxed);
    active_protocol_mode.store(new_mode.as_u8(), Ordering::Relaxed);

    drop(active_guard);
    Ok(())
}

/// Per-protocol timing values the DSP windowing thread needs, derived once at
/// startup from a [`pancetta_ft8::ProtocolParams`] via [`derive_dsp_timing`].
///
/// Threading these in (rather than hardcoding FT8 constants in the DSP thread)
/// lets mode=FT4 run a 5.04s window + 6.5s decode phase + 7.5s overlap while
/// mode=FT8 stays byte-identical to the historical 12.64 / 13 / 15×rate values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DspTiming {
    /// Decode window length in 12 kHz samples (FT8 → 151_680, FT4 → 60_480).
    pub window_samples: usize,
    /// Phase past the slot boundary at which the decode fires (FT8 → 13s,
    /// FT4 → 6.5s): `cycle_duration − decode_margin`.
    pub decode_phase: SignedDuration,
    /// Overlap retained between windows in 12 kHz samples — one full cycle
    /// (FT8 → 180_000 = 15×rate, FT4 → 90_000 = 7.5×rate).
    pub overlap_samples: usize,
    /// Slot length in nanoseconds (FT8 → 15e9, FT4 → 7.5e9). Fed to the
    /// `*_with_period` slot helpers.
    pub slot_ns: i64,
}

/// Margin (seconds) subtracted from the protocol's `cycle_duration` to get the
/// decode-trigger phase: the decode fires this long *before* the next slot
/// boundary, after the transmission's symbols have ended (FT8 tx is 12.64s of a
/// 15s cycle → 2.0s margin → fire at 13s; FT4 tx is 5.04s of a 7.5s cycle, so a
/// 1.0s margin fires at 6.5s, comfortably after symbol-end with headroom for the
/// QSO state machine before the next TX boundary).
fn decode_margin_secs(protocol: pancetta_ft8::Protocol) -> f64 {
    match protocol {
        pancetta_ft8::Protocol::Ft8 => 2.0,
        _ => 1.0,
    }
}

/// Derive the DSP windowing timing from the active protocol's parameters.
///
/// Pure function (no clock, no I/O) so it is unit-testable. The FT8 invariant is
/// the hard regression guard: for `ProtocolParams::ft8()` this MUST yield the
/// historical 12.64s window (151_680 samples), 13s decode phase, and 15×rate
/// (180_000) overlap — see `derive_dsp_timing_ft8_byte_identical`.
pub(crate) fn derive_dsp_timing(pp: &pancetta_ft8::ProtocolParams) -> DspTiming {
    // Window covers the transmission's symbols: num_symbols × symbol_period.
    let window_seconds = pp.num_symbols as f64 * pp.symbol_period;
    let window_samples = (FT8_SAMPLE_RATE as f64 * window_seconds) as usize;

    // Decode fires `decode_margin` before the next boundary.
    let decode_phase_secs = pp.cycle_duration - decode_margin_secs(pp.protocol);
    let decode_phase = SignedDuration::from_nanos((decode_phase_secs * 1e9) as i64);

    // Overlap retained between windows = one full cycle.
    let overlap_seconds = pp.cycle_duration;
    let overlap_samples = (FT8_SAMPLE_RATE as f64 * overlap_seconds) as usize;

    DspTiming {
        window_samples,
        decode_phase,
        overlap_samples,
        slot_ns: pp.slot_ns(),
    }
}

/// How recently the operator must have interacted with the console for the
/// autonomous engine to be allowed to INITIATE contact (call CQ / pounce).
///
/// FCC §97.221: a station under *automatic* control (no control operator at the
/// control point) must not ORIGINATE on the standard FT8 frequencies — it may
/// only respond to interrogation. We treat any console keypress as proof the
/// operator is present (local control), which lifts the initiation restriction
/// for this window. Headless or idle → presence goes stale → respond-only
/// initiation (in-progress QSOs still continue). See
/// `docs/fcc-part97-compliance.md`.
pub(crate) const OPERATOR_PRESENCE_WINDOW: Duration = Duration::from_secs(120);

/// `true` if the operator interacted with the console within
/// [`OPERATOR_PRESENCE_WINDOW`]. `last_input_ms` holds Unix-epoch milliseconds
/// of the last console keypress (0 = never seen / headless).
pub(crate) fn operator_present_now(last_input_ms: &std::sync::atomic::AtomicU64) -> bool {
    let last = last_input_ms.load(std::sync::atomic::Ordering::Relaxed);
    if last == 0 {
        return false;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    now_ms.saturating_sub(last) < OPERATOR_PRESENCE_WINDOW.as_millis() as u64
}

/// PAN-376: the data directory station state lives in.
///
/// Under the test-only `pancetta_home_override` (a test **home**) it is
/// `<home>/.pancetta`, so the in-process test seams keep their meaning;
/// otherwise it is the process data directory (`--data-dir`, else
/// `~/.pancetta`). `None` only with no override, no `--data-dir` and no home.
pub(crate) fn data_dir_for(home_override: Option<&std::path::Path>) -> Option<PathBuf> {
    match home_override {
        Some(home) => Some(home.join(pancetta_core::data_dir::DEFAULT_DIR_NAME)),
        None => pancetta_core::data_dir::try_current(),
    }
}

use anyhow::{Context, Result};
use jiff::SignedDuration;
use pancetta_config::Config;
use pancetta_core::time::SignedDurationExt as _;
use pancetta_core::time::UtcTimestamp;
use pancetta_ft8::Ft8Config;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use tracing::{error, info, span, warn, Level};

use crate::message_bus::{ComponentId, ComponentMessage, MessageBus, MessageType};

use restart_budget::RestartBudget;
use util::resample_linear;

/// Decoder frequency hints, with read-time expiry for a recently vacated offset.
#[derive(Copy, Clone, Debug, PartialEq)]
struct ActiveQsoFreq {
    primary_hz: f64,
    secondary: Option<(f64, UtcTimestamp)>,
}

impl ActiveQsoFreq {
    fn live_secondary_hz(&self, now: UtcTimestamp) -> Option<f64> {
        self.secondary
            .and_then(|(hz, expires_at)| (now < expires_at).then_some(hz))
    }
}

/// Application coordinator that manages all Pancetta components
pub struct ApplicationCoordinator {
    gain_sweep_original: Arc<std::sync::Mutex<Option<pancetta_hamlib::ReceiveGain>>>,
    gain_sweep_options: Option<gain_sweep_runtime::GainSweepOptions>,
    pub(crate) sweep_capture: Arc<std::sync::Mutex<pipeline::GainCaptureRegistry>>,
    /// Unique instance identifier
    id: uuid::Uuid,

    /// Application configuration (hot-reloadable)
    config: Arc<RwLock<Config>>,

    /// Central message bus for inter-component communication
    message_bus: MessageBus,

    /// Named component task handles for health monitoring
    tui_failure: Arc<std::sync::Mutex<Option<String>>>,
    named_task_handles: Vec<(ComponentId, JoinHandle<Result<()>>)>,

    decode_handles: Option<pipeline::DecodePipelineHandles>,

    /// Restart bookkeeping (rolling-window budget + capped-exponential
    /// backoff) for the supervisor's `check_task_handles` restart dispatch.
    restart_budget: RestartBudget,

    /// Component health status map (shared with health monitor task)
    component_status: Arc<RwLock<HashMap<ComponentId, ComponentStatus>>>,

    /// Managed rigctld child process (killed on shutdown)
    rigctld_process: Option<ptt_line::ManagedRigctld>,
    /// PAN-476: PTT arguments and host/port of the child in `rigctld_process`.
    rigctld_spawned_ptt: Option<(ptt_line::RigctldPtt, String, u16)>,
    /// PAN-542: retry a managed spawn after its old PTT line is confirmed low.
    rigctld_start_deferred: bool,
    /// PAN-611: set while the managed rigctld child has exited mid-session
    /// and rig control is being recovered; `None` when healthy or when the
    /// rigctld is external (pancetta does not own that process).
    pub(crate) managed_rigctld_recovery: Option<ManagedRigctldRecovery>,
    pub(crate) rig_handle: Option<Arc<dyn pancetta_hamlib::RigControl + Send + Sync>>,
    /// PAN-357: the serial PTT line, opened once and held for the session.
    /// `start_hamlib_component` reconciles it with `rig.ptt` and wraps the rig
    /// in `ptt_line::LineKeyedRig` when it has a target; shutdown lowers and
    /// latches it alongside the Hamlib drain.
    pub(crate) ptt_line: Arc<ptt_line::PttLine>,
    /// PAN-251 test seam: when set, `start_hamlib_component` uses this rig
    /// instead of `MockRig::default()` on the rig-control-disabled path.
    #[cfg(test)]
    pub(crate) test_mock_rig: Option<Arc<dyn pancetta_hamlib::RigControl + Send + Sync>>,
    /// PAN-686 test seam: when set, `start_hamlib_component` reads the PTT
    /// watchdog's clocks (key-down stamp, restart seed and tick) through this
    /// instead of `ArmTime::now`. A field, so a supervisor restart keeps it.
    #[cfg(test)]
    pub(crate) test_arm_clock: Option<Arc<dyn Fn() -> pancetta_agent::arm::ArmTime + Send + Sync>>,
    /// PAN-357 test seam: when set, `start_hamlib_component` keys this serial
    /// PTT device on either rig path, whatever `rig.ptt` says.
    #[cfg(test)]
    pub(crate) test_ptt_line_device: Option<String>,
    /// PAN-541 test seam: when set, replaces the bind budget
    /// `start_hamlib_component` gives a freshly spawned managed rigctld.
    #[cfg(test)]
    pub(crate) test_managed_rigctld_bind_wait: Option<Duration>,
    /// PAN-555 test seam: called after a failed bind probe, before the liveness check.
    #[cfg(test)]
    pub(crate) test_managed_rigctld_after_failed_probe: Option<Box<dyn FnMut() + Send + Sync>>,
    /// PAN-89: `true` when `rig_handle` is a real CAT link (rig control
    /// enabled, not `PANCETTA_MOCK_RIG`), set alongside it in
    /// `start_hamlib_component`. A MockRig accepting PTT-off says nothing
    /// about the radio, so teardown only clears `ptt_off_unconfirmed` when
    /// this is set.
    pub(crate) rig_handle_is_real: bool,
    /// PAN-618: whether the installed Hamlib generation keys on audio only
    /// (I15 route `AudioOnly`, with no retained RTS line): `None` before any
    /// generation installed a rig. Shutdown's direct rigctld `T 0` is skipped
    /// only while this is `Some(true)`, so a previous hardware route (or no
    /// route yet) keeps its independent unkey.
    pub(crate) installed_audio_keyed: Option<bool>,
    /// PAN-618: output generation, advanced by VOX halts and switches
    /// between hardware and audio keying. The worker tags each play with
    /// the value it sampled when it took the request.
    pub(crate) vox_halt_generation: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) hamlib_children: Option<hamlib::HamlibChildren>,
    pub(crate) hamlib_orphans: Vec<tokio::task::AbortHandle>,
    /// PAN-19 round-5 (Codex P1): the LATEST `SetFrequency`/`SetSplit`
    /// command that failed to replay during a Hamlib teardown (the replay
    /// channel stayed full through `replay_or_fallback`'s bounded retry).
    /// Delivered to the NEXT Hamlib generation once its message loop
    /// confirms readiness (`LoopReadyOutcome::Ready`), instead of being
    /// silently dropped. `SetFrequency` is largely self-healing (the poll
    /// loop re-reads and re-publishes the rig's actual frequency every
    /// 500ms regardless), but `SetSplit` is NOT -- nothing else in this
    /// codebase re-asserts or re-polls split state, so a dropped
    /// `SetSplit` could leave the rig silently holding stale split config
    /// (e.g. still split-on with an old TX frequency) with nothing to
    /// notice or correct it -- a real off-frequency-TX risk, not just
    /// cosmetic staleness. Only the latest of each type is kept (no need
    /// to replay a stale sequence of intermediate changes, just the final
    /// desired state), and `SetPtt` never lands here -- it uses the
    /// direct-rig fallback in `replay_or_fallback` instead, since PTT-off
    /// must never wait for a future restart to complete.
    ///
    /// PAN-19 round-10 review (Codex P1): `Arc<Mutex<..>>`, not a plain
    /// `Option`, because `deliver_pending_hamlib_state`'s ORIGINAL fix
    /// (round-7) only ever ran once, synchronously within
    /// `start_hamlib_component` -- if the brand-new channel happened to be
    /// momentarily full at that exact instant, the pending command sat
    /// stranded until the NEXT full Hamlib restart, even though the
    /// channel likely had room again moments later. The Hamlib polling
    /// task (a separately-spawned task with no `&mut self`) now ALSO
    /// retries delivery every ~500ms tick, so this needs to be shared,
    /// thread-safely-mutable state both that task and
    /// `start_hamlib_component`/`replay_or_fallback` can reach without
    /// `&mut self` -- same shape as `last_freq_command` below.
    ///
    /// PAN-35 (round-16 review, Codex P2): keyed by `pancetta_hamlib::Vfo`
    /// (A vs B), not a single shared slot. The remote QSY path
    /// (`station_agent`) can send `SetFrequency` for either VFO; a single
    /// shared slot/supersession domain let a newer VFO-A command wrongly
    /// discard (as "superseded") an older still-pending VFO-B command, or
    /// let one VFO's retry silently overwrite the other's tracking --
    /// changing A must never affect B's pending state or vice versa.
    pub(crate) hamlib_pending_frequency:
        Arc<std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>>,
    pub(crate) hamlib_pending_split: Arc<std::sync::Mutex<Option<ComponentMessage>>>,
    /// Authorization refresh child owned by the current StationAgent generation.
    pub(crate) station_agent_poll: Option<tokio::task::AbortHandle>,
    /// PAN-103: live authorization handles of the running station-agent
    /// session (`None` when the component is inert). Used by the config
    /// reload handler to revoke `tx_allow_list` removals without a restart.
    pub(crate) station_agent_live: Option<station_agent::StationAgentLiveHandles>,
    /// PAN-103: the config-file watcher. Watching stops when it is dropped.
    config_reload_watcher: Option<pancetta_config::hot_reload::ConfigHotReload>,
    /// PAN-103: the config file path as the operator gave it, symlinks NOT
    /// resolved (`config_path` is the absolute, link-preserving write path).
    /// Reloads read
    /// and watch this path so repointing a symlinked config is picked up.
    /// Defaults to `config_path`; `main.rs` sets it via
    /// [`ApplicationCoordinator::set_config_watch_path`].
    pub(crate) config_watch_path: PathBuf,
    /// PAN-103: `config_watch_path`'s own directory, as given and resolved.
    /// The watcher always watches it.
    config_link_dirs: Vec<PathBuf>,
    /// PAN-103: the directory of `config_watch_path`'s current symlink
    /// target, when that is not one of `config_link_dirs`. Also watched.
    config_target_dir: Option<PathBuf>,
    /// PAN-601: `config_watch_path`'s current symlink target file (the path
    /// itself, canonicalized, when it is not a symlink). The watcher reloads
    /// on events naming this file, the config path's own file name, or
    /// another file `config_dependency_files` lists.
    config_target_file: Option<PathBuf>,
    /// PAN-103: the watched file's non-fatal load warnings as last loaded.
    /// A reload shows only warnings not already in this list.
    config_file_warnings: Vec<String>,
    /// PAN-103: reload outcomes forwarded from the watcher; taken by
    /// `run_main_loop` (mirrors `hamlib_reconnect_rx`).
    config_reload_rx: Option<tokio::sync::mpsc::Receiver<config_reload::ConfigReloadOutcome>>,
    /// PAN-103: the watched config file's content as last loaded. Saved edits
    /// are measured against it, not against `config` (which may also hold
    /// values from other config files or `PANCETTA_*` environment variables).
    config_file_baseline: Option<Config>,
    /// PAN-103: loads and validates the merged configuration the way startup
    /// did, when the watched file is only one of several merged sources (no
    /// `--config`); reloads apply that. `None` when the watched file is the
    /// whole configuration (`--config`): reloads load the file alone.
    config_reload_loader: Option<config_reload::ConfigReloadLoader>,

    /// PAN-43/45 follow-up (Codex round 2 on PR #342): self-CQ attempt IDs
    /// whose dispatch failed but whose `AutonomousCqDispatchFailed`
    /// rollback notification could not be delivered even after the QSO
    /// task's own bounded message-bus retries -- same shape/reasoning as
    /// `hamlib_pending_frequency` above (PAN-19 round 10): a message
    /// loop's own bounded channel can't be trusted alone for a
    /// safety-relevant correction under sustained backpressure, so this is
    /// shared, thread-safely-mutable state both the QSO task (writer, on
    /// exhausted retries) and the Autonomous task (reader/drainer, once
    /// per `slot_interval` tick) can reach without `&mut self`. Draining
    /// this is the queue-independent fallback -- it never goes through
    /// `message_bus` at all.
    pending_autonomous_cq_dispatch_failures: Arc<std::sync::Mutex<Vec<u64>>>,
    #[cfg(test)]
    qso_admission_for_test: Option<Arc<tokio::sync::Mutex<()>>>,
    /// First-frame autonomous CQ markers survive backlog bundling without changing the wire schema.
    autonomous_cq_attempts: Arc<
        std::sync::Mutex<std::collections::HashSet<(String, Option<pancetta_qso::TxAttemptId>)>>,
    >,
    /// PAN-302: message ids of self-CQ TX dispatches the autonomous engine
    /// sent, with the dispatch instant for retention pruning. The TX
    /// worker's final pre-PTT permission recheck refuses an engine-dispatched
    /// self-CQ when the file disables autonomy; `ComponentMessage::source`
    /// alone cannot identify one (any bus participant can name Autonomous as
    /// the source — PAN-277's shutdown fixture does), so the engine marks
    /// what it actually dispatched.
    autonomous_self_cq_dispatches:
        Arc<std::sync::Mutex<std::collections::VecDeque<(u64, std::time::Instant)>>>,

    /// PAN-72: mailbox of resolved-needed TX-offset actions for in-progress
    /// QSOs, pushed by the QSO event-forwarding task (`coordinator/qso.rs`)
    /// on `QsoEvent::TxOffsetActionNeeded`, drained once per 15s slot by the
    /// Autonomous task (`coordinator/autonomous.rs`) — same
    /// push-mailbox/drain-once-per-tick shape as
    /// `pending_autonomous_cq_dispatch_failures` above.
    /// Each entry carries the staleness token
    /// (`QsoMetadata::advance_generation`) the action was raised at, so a
    /// request the QSO has since advanced past is discarded at commit time
    /// instead of dragging it off the offset that just worked (PAN-72,
    /// Codex round 1 on PR #350, finding 8).
    pending_qso_offset_requests:
        Arc<std::sync::Mutex<Vec<pancetta_qso::qso_manager::OffsetActionRequest>>>,

    /// PAN-72: one-shot flag set by the TUI's `u` "nudge" keystroke when NO
    /// QSO is currently active (`active_tx_qsos` empty at dispatch time) --
    /// the CQ-hunting fallback of `TuiCommand::NudgeTxOffset`. Drained once
    /// per `slot_interval` tick by the Autonomous task, which forwards it
    /// into `AutonomousOperator::request_manual_switch`. The "active QSO"
    /// branch instead feeds `pending_qso_offset_requests` directly (the
    /// existing Task 8/9 mailbox/drain pipeline) rather than using this flag.
    pending_cq_offset_nudge: Arc<std::sync::atomic::AtomicBool>,

    /// Application state
    is_running: Arc<AtomicBool>,
    shutdown_signal: Arc<AtomicBool>,
    /// Operator-requested abort of the in-flight TX without exiting.
    /// F8 → TUI sets this true; the TX worker's interruptible_sleep wakes,
    /// drops PttGuard (PTT-off), sends TransmitComplete failure, resets
    /// the flag at the start of the next message, and continues.
    /// Distinct from `shutdown_signal` (which means "stop the whole app").
    abort_current_tx: Arc<AtomicBool>,
    /// Operator runtime intent, initialized once per application lifetime.
    /// Headless startup opts in; interactive startup requires the operator's
    /// toggle. File permission is a separate gate. Component restarts and
    /// file re-enables must never clear an operator pause or emergency stop.
    autonomous_enabled_runtime: Arc<AtomicBool>,
    /// Effective file permission, published by both reload paths.
    autonomous_config_enabled: Arc<AtomicBool>,
    /// Final PTT refusal cap; publication is serialized with key-down.
    tx_late_max_ms_live: Arc<std::sync::atomic::AtomicU64>,

    /// Global tri-state TX policy (`pancetta_core::TxPolicy` encoded via
    /// `as_u8`/`from_u8`). Initialized to `Full`. Orthogonal to
    /// `autonomous_enabled_runtime`: the autonomous-initiation gate
    /// requires BOTH the autonomous runtime gate open AND the policy to
    /// allow initiation. Read by:
    ///   - the TX worker (`tx.rs`) as the hard mute — `Disabled` consumes
    ///     a `TransmitRequest`/`MultiTransmitRequest` without keying PTT;
    ///   - the autonomous loop (`autonomous.rs`) — `RespondOnly`/`Disabled`
    ///     suppress autonomous *initiations* (CQ-self, hunt/pounce);
    ///   - the command relay (`tui_relay.rs`) — refuses `StartCq` and
    ///     `CallStation` when the policy is not `Full`, and echoes the
    ///     policy back to the TUI banner.
    ///
    /// QSO-in-progress messages and answering callers stay allowed under
    /// `RespondOnly` (only `Disabled` mutes them, at the TX worker).
    tx_policy: Arc<std::sync::atomic::AtomicU8>,
    /// Number of active supervisor-owned hard mutes. Non-zero while Hamlib is
    /// being torn down and reacquired; separate from operator TX policy.
    pub(crate) tx_restart_inhibit: Arc<AtomicU32>,
    /// PAN-33: count of `tx_restart_inhibit` increments `handle_finished_task`
    /// has `mem::forget`'d (permanently leaked) for a Hamlib crash it believed
    /// was terminal. A later successful restart of Hamlib -- reached via the
    /// early-return guard's budget-aware fallthrough when that same crash is
    /// rediscovered on a subsequent health pass -- pays every one of these
    /// back (see `handle_finished_task`'s `Ok(())` restart-dispatch arm), so
    /// `tx_restart_inhibit` doesn't get stuck above zero once Hamlib actually
    /// recovers. Only ever touched from the single-threaded supervisor path
    /// (`run_main_loop` -> `check_task_handles` -> `handle_finished_task`), so
    /// a plain counter is enough -- no atomic/lock needed.
    pub(crate) hamlib_leaked_tx_inhibits: u32,
    /// PAN-19 round-7 review (Codex P1): whether the CURRENT Hamlib
    /// generation's message loop has confirmed it's actually consuming
    /// commands. Independent of, and orthogonal to, `tx_restart_inhibit`
    /// above: `TxInhibitGuard` (health.rs) releases the moment
    /// `start_hamlib_component` RETURNS -- which happens even on a
    /// `LoopReadyOutcome::TimedOut` (round-5's `classify_loop_ready` in
    /// hamlib.rs), because that path must stay non-bailing to preserve the
    /// HIGH fix (a slow rig must never hard-fail startup). But "startup
    /// didn't hard-fail" and "TX may now be un-inhibited" are NOT the same
    /// property -- conflating them was the round-7 bug. This flag gates
    /// PTT directly at TX key-time (`tx_hard_mute_reason` in `tx.rs`),
    /// independent of the restart-supervision counter, so a `TimedOut`
    /// startup still keeps PTT blocked until the loop genuinely confirms
    /// readiness, without ever making a slow rig fail startup.
    ///
    /// Defaults to `true` (i.e. un-gated by this mechanism) so replay
    /// mode -- where `start_hamlib_component` never runs at all and no
    /// transmitter is under control -- is never gated by a flag nothing
    /// would ever set (PAN-331 removed the `pancetta-hamlib` feature). `start_hamlib_component`
    /// resets this to `false` at the very start of every call (first boot
    /// AND every restart) and only sets it back to `true` once the
    /// message loop genuinely confirms readiness (or, on the mock/
    /// disabled-rig path, immediately -- that path's connect/PTT/
    /// frequency-read sequence and message-loop start are local and fast
    /// enough that there's no meaningful "is the loop actually ready" gap
    /// to guard there).
    pub(crate) hamlib_command_loop_ready: Arc<AtomicBool>,

    /// PAN-19 round-17 review (Codex P1): "keep readiness cleanup scoped to
    /// its Hamlib generation". Monotonic epoch bumped once at the very top
    /// of every `start_hamlib_component` call (first boot AND every
    /// restart) -- `HamlibLoopReadyGuard` (round 11) tags itself with
    /// whatever generation was current when it was constructed, and its
    /// `Drop` only clears `hamlib_command_loop_ready` if THIS field still
    /// matches that generation. Without this, an orphaned watchdog
    /// retained across a restart specifically because teardown couldn't
    /// confirm PTT-off (`hamlib_orphans`, MEDIUM #2) holds a guard from
    /// the OLD generation; when it's finally aborted (once the NEW
    /// generation proves it's PTT-safe, round 12), that stale guard's
    /// `Drop` would otherwise unconditionally clobber the flag the NEW
    /// generation just correctly set `true` back to `false` --
    /// permanently muting an otherwise healthy restart, since nothing else
    /// ever sets it back. Comparing against this generation counter at
    /// drop time makes a stale prior-generation guard a no-op instead.
    pub(crate) overload_measurements: (
        crossbeam_channel::Sender<receive_overload::Measurement>,
        crossbeam_channel::Receiver<receive_overload::Measurement>,
    ),
    pub(crate) overload_capture_epoch: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) overload_connection: Arc<std::sync::atomic::AtomicU64>,
    pub(crate) hamlib_generation: Arc<std::sync::atomic::AtomicU64>,

    /// PAN-19 round-16 review (Codex P1): "keep restored rig state pending
    /// through CAT application". `hamlib_command_loop_ready` above and the
    /// `hamlib_pending_frequency`/`hamlib_pending_split` slots (round 14)
    /// together still leave a gap: `deliver_pending_hamlib_state` clears a
    /// pending slot as soon as the command is successfully HANDED OFF onto
    /// the channel -- but the message loop hasn't actually attempted the
    /// underlying `set_frequency`/`set_split_freq`/`set_split` CAT call
    /// yet, let alone learned its result. A PTT-on whose gate-check lands
    /// in that window (the pending slot already looks empty; the message
    /// loop is now awaiting the CAT call) gets queued BEHIND the state
    /// command and will proceed to key the rig once consumed, regardless
    /// of whether the CAT call that was in flight when it was gated
    /// through ultimately succeeds or fails.
    ///
    /// The message loop's SetFrequency/SetSplit arms bracket this for the
    /// exact duration of the underlying rig I/O call -- and only that
    /// duration, so ordinary PTT-on requests pay nothing extra.
    /// `tx_hard_mute_reason` treats a nonzero count the same as "pending
    /// state undelivered": refuse PTT.
    ///
    /// PAN-19 round-19 review (Codex P1): "count every pending command
    /// handoff". This used to be an `AtomicBool` -- but there can
    /// legitimately be TWO outstanding handoffs at once (a pending
    /// `SetFrequency` AND a pending `SetSplit` delivered together by the
    /// same `deliver_pending_hamlib_state` call, round 17's fix #2). A
    /// boolean can only represent "at least one outstanding"; clearing it
    /// to `false` the instant the FIRST of two completes wrongly reported
    /// "none outstanding" while the second was still live, letting a
    /// concurrent PTT-on slip through and key the rig while a CAT
    /// operation for the other pending kind was genuinely still applying
    /// (or about to be rolled back on failure). Now a count: incremented
    /// on each handoff (producer side, `mark_in_flight_then_send`) or CAT-
    /// call start (consumer side, `HamlibCommandInFlightGuard`), and
    /// decremented on each one's own retirement (success, rollback, OR
    /// discard-as-superseded -- see round-19 finding #2). `tx_hard_
    /// mute_reason` gates on "count > 0", not a boolean.
    ///
    /// Defaults to `0` (nothing in flight) -- the correct "not gated"
    /// state for replay mode, where Hamlib never starts, matching
    /// `hamlib_command_loop_ready`'s own default-to-permissive convention
    /// above.
    pub(crate) hamlib_command_in_flight: Arc<std::sync::atomic::AtomicU32>,

    /// Even when receive gain is settled; odd during a receive-band retune.
    pub(crate) receive_gain_epoch: Arc<std::sync::atomic::AtomicU64>,

    /// Operator TX-frequency mode (`pancetta_core::TxFreqMode` as `u8`),
    /// default `Hold`. Shared with the QSO engine (gates the adaptive stall
    /// detector's `TxOffsetActionNeeded` emission) and the autonomous operator
    /// (gates the smart-frequency allocator, the manual `u` nudge, and
    /// collision-listen jitter). In `Hold` the operator's picked offset is
    /// sticky; `Auto` lets pancetta choose/adjust it. Toggled from the TUI
    /// (`f`). Orthogonal to [`Self::tx_policy`].
    tx_freq_mode: Arc<std::sync::atomic::AtomicU8>,

    /// PAN-39: generation counter bumped alongside every `tx_freq_mode`
    /// store (see `tui_relay.rs`'s `ToggleTxFreqMode`/`SetTxOffset`
    /// handlers). Lets the autonomous operator detect a Hold/Auto
    /// transition it didn't directly observe — e.g. an Auto -> Hold -> Auto
    /// round trip that completed entirely between two `decide_at` polling
    /// cycles — without needing a direct handle from `tui_relay.rs`'s
    /// command handlers into the operator (which lives behind its own
    /// `Arc<Mutex<..>>` elsewhere in this struct).
    tx_freq_mode_generation: Arc<std::sync::atomic::AtomicU32>,

    /// Unix-epoch milliseconds of the operator's last console keypress (0 =
    /// never / headless). Stamped by the TUI key handler, read by the autonomous
    /// engine's FCC §97.221 presence gate (see [`operator_present_now`]).
    last_operator_input_ms: Arc<std::sync::atomic::AtomicU64>,
    service_notify: Arc<service_notify::ServiceNotify>,
    startup_time: Instant,

    /// Configuration
    audio_device: Option<String>,
    no_audio: bool,
    /// True only when the real-device audio relay was started. Audio relay
    /// completion is unexpected only in this mode; no-audio and stub exits
    /// remain intentional.
    pub(crate) audio_path_supervised: bool,
    headless: bool,
    /// PAN-571: run the plain, line-by-line front end (`--plain`) in the
    /// TUI's place. Same relay, command task and presence atomic (I46).
    plain_front_end: bool,

    /// WAV file playback path (if set, runs in playback mode)
    wav_path: Option<PathBuf>,

    /// Directory of sequential WAV captures to replay through the full
    /// pipeline at real-time cadence (see `--replay` in `main.rs`). Checked
    /// by `start_audio_pipeline` (`audio.rs`) ahead of the stub/real-device
    /// branches.
    pub(crate) replay_path: Option<PathBuf>,

    /// PAN-62: the actual config file `main.rs` loaded from -- `--config
    /// <path>` if the operator passed one, else the same default
    /// `~/.pancetta/pancetta.toml` `load_configuration_with_warnings`
    /// falls back to. `tui_relay.rs`'s SelectDevice/SelectRig/
    /// SaveRigBookmark/DeleteRigBookmark handlers persist here instead of
    /// a hardcoded `~/.pancetta/pancetta.toml`, so an operator running
    /// under `--config <custom-path>` has their picker/bookmark saves
    /// land in the file that actually gets reloaded on restart. PAN-200:
    /// this path is absolute but symlinks are not resolved until each TUI
    /// write runs, so a repointed link sends saves to its current target.
    pub(crate) config_path: PathBuf,
    pub(crate) tx_drive: Arc<tx_drive::TxDrive>,
    pub(crate) tx_drive_config_path: PathBuf,

    /// PAN-62 review round 2 (Codex P1): whether `config_path` is TOML
    /// (the targeted setters `SelectDevice`/`SelectRig`/`SaveRigBookmark`/
    /// `DeleteRigBookmark` write through only understand TOML). Computed
    /// ONCE at startup from the raw `--config` path (see `main.rs`'s
    /// `config_write_is_toml` for why it uses the as-given path's name)
    /// and stored here so the TUI relay
    /// loop never performs synchronous disk I/O to check it -- that loop
    /// also services OperatorEmergencyStop/StopTx/TogglePtt/AbortQso, and
    /// a stalled filesystem must never suspend those.
    pub(crate) config_write_is_toml: bool,

    /// PAN-41 round 3: test-only home override for the data directory
    /// `start_qso_component` otherwise always derives from the process data
    /// directory (PAN-376: `--data-dir`, else `~/.pancetta`; see
    /// [`data_dir_for`])
    /// -- including under `--replay`, whose own documented contract is to
    /// still *read* the real ADIF/index for duplicate/DX-Hunter history
    /// seeding (only writes are suppressed). Without this, an in-process
    /// test that merely sets `replay_path` to a dummy value (to satisfy
    /// `replay_mode()`) still reads whatever real `~/.pancetta/qsos.adi`
    /// happens to exist on the machine running the test. Always `None` in
    /// production (nothing outside `#[cfg(test)]` code ever sets it); test
    /// helpers set this to an isolated temp dir.
    pub(crate) pancetta_home_override: Option<PathBuf>,

    /// PAN-270: the canonical session record (the operator's last live
    /// TX-frequency mode and decode-effort choices, plus the effort record's
    /// config baseline). Resolved once in `new` from
    /// `~/.pancetta/session_state.json`; every live mutation (`e` cycle,
    /// `f` toggle, `o` set/clear) updates exactly its own field and rewrites
    /// the file through `session_state::persist_session_choice`.
    session_record: Arc<std::sync::Mutex<session_state::SessionRecord>>,
    /// The resolved session-state file path (`None` only when no home
    /// directory can be resolved at all — then persistence is disabled and
    /// defaults apply).
    session_state_path: Option<PathBuf>,
    /// PAN-270: the operator-facing startup facts (what was restored /
    /// superseded / ignored), consumed once by the TUI relay's startup seed
    /// so the console and the log lines can never diverge.
    session_report: session_state::SessionReport,

    /// PAN-232: test-only override for the QRZ XML endpoint the QSO upload
    /// subscriber's `QrzXmlClient` talks to, so a coordinator test can point it
    /// at a server that never answers. Always `None` in production (nothing
    /// outside `#[cfg(test)]` code ever sets it).
    pub(crate) qrz_xml_base_url_override: Option<String>,

    /// One-shot test transmission. If Some, after startup the coordinator
    /// injects a single TransmitRequest with this message text and shuts
    /// down on TransmitComplete. Used for hardware bench validation.
    test_tx: Option<String>,
    test_tx_offset: f64,

    /// Cached station lookup for priority scoring (shared between QSO and autonomous components).
    cached_lookup: std::sync::Arc<crate::priority_evaluator::CachedStationLookup>,

    /// cqdx.io integration bridge (None = degraded mode).
    cqdx_bridge: Option<std::sync::Arc<crate::cqdx_bridge::CqdxBridge>>,

    /// TUI message sender kept by `open_tui_message_channel` when
    /// `start_tui_pipeline` opens the channel; `None` when headless. Read by
    /// `start_cqdx_component` so cqdx live spots reach DX Hunter (PAN-562).
    tui_msg_tx: Option<crossbeam_channel::Sender<pancetta_tui::tui_runner::TuiMessage>>,

    /// Sender for waterfall data to the autonomous operator. Created at
    /// construction time (alongside `waterfall_to_auto_rx`) so it's already
    /// `Some` by the time `start_pipeline()` spawns the FT8 thread that
    /// clones it — see the comment at the call site in `new()`.
    waterfall_to_auto_tx: Option<crossbeam_channel::Sender<Vec<Vec<f32>>>>,

    /// Receiver half. The coordinator keeps it for its whole life, and every
    /// `start_autonomous_component` (the first start and each supervisor
    /// restart, PAN-604) hands its task a clone, as `DecodePipelineHandles`
    /// does for the decode stages. Receiver clones share one queue, so only
    /// a live Autonomous task consumes rows.
    waterfall_to_auto_rx: crossbeam_channel::Receiver<Vec<Vec<f32>>>,

    /// Shared active-QSOs AP state for FT8 AP3/AP4/Ap5 decoding.
    ///
    /// Task 5 (gap 2/4, docs/ap-decoding-design.md §1): the QSO component
    /// ranks ALL currently-active QSOs by `PriorityScorer::evaluate_cq` and
    /// writes the ranked+capped (`Ft8Config::max_ap_qsos`) list here,
    /// highest-priority first. The FT8 decoder thread reads it and derives
    /// both `ApContext.active_qsos` (the full list) and the back-compat
    /// singular `ApContext.active_qso` (`active_qsos.first().cloned()`) from
    /// the SAME read, so the two can never disagree.
    active_qso_ap: std::sync::Arc<std::sync::RwLock<Vec<pancetta_ft8::QsoAp>>>,

    /// hb-091 scoped fast-path: most recent active QSO partner's audio
    /// frequency in Hz. Updated by the QSO component alongside
    /// `active_qso_ap`; read by the FT8 decoder thread to scope an
    /// early scoped decode pass at the partner's known location.
    /// `None` when no QSO is active.
    ///
    /// PAN-72 round-8 redesign (fix 2): `primary_hz` is the primary hint (this
    /// field's original single-`f64` meaning, unchanged derivation); `secondary` is
    /// an optional SECONDARY hint — the still-in-grace offset an unanswered
    /// `CallingCq` relocated away from (see `coordinator::qso`'s
    /// `secondary_decoder_hint_freq_for`). `secondary` is `None` for every case
    /// except that one (established QSO, no pre-switch offset, or grace
    /// expired), so `compute_narrow_filter_bins_default_dual(primary, None,
    /// ..)` behaves byte-identically to the old single-frequency form.
    ///
    /// PAN-72 round-9 fix (Codex round 9, finding 1): the secondary's inner
    /// `Option` now pairs the frequency with its own `expires_at`
    /// (`(f64, UtcTimestamp)`) rather than just the frequency. The old
    /// shape let a secondary's grace-expiry go unevaluated forever once no
    /// further `StateChanged`/`TxOffsetApplied` event arrived to recompute
    /// it — carrying `expires_at` through lets the FT8 decode loop
    /// re-derive freshness at every READ instead
    /// (`compute_narrow_filter_bins_dual_with_expiry`), without a lock
    /// upgrade or extra write contention.
    active_qso_freq_hz: std::sync::Arc<std::sync::RwLock<Option<ActiveQsoFreq>>>,

    /// hb-062 FP filter: applied between decode merge and broadcast in the
    /// FT8 thread. Inner `None` = filter disabled (default). When enabled,
    /// drops decodes whose extracted callsigns don't appear in operator-ADIF
    /// + rolling-window + cqdx-spotted sources.
    ///
    /// Shared `RwLock` (same pattern as `active_qso_ap`/`active_qso_freq_hz`
    /// below), NOT a plain `Option` captured by value at thread-spawn time:
    /// the production filter is built later in `run()` (after the cqdx
    /// bridge's async startup), well after `start_pipeline()` has already
    /// spawned the FT8 thread and cloned this field. A plain `Option` clone
    /// would permanently capture `None`, silently disabling the filter for
    /// the life of the process — the FT8 thread reads this fresh every
    /// window instead.
    fp_filter: std::sync::Arc<
        std::sync::RwLock<Option<std::sync::Arc<pancetta_qso::CallsignContinuityFilter>>>,
    >,

    /// Shared cross-slot state (hb-048 a7 / hb-057 DT history / hb-173
    /// within-QSO context substrate). Populated by the FT8 decoder thread
    /// after each successful, FP-filter-accepted decode; consumed by
    /// downstream hypotheses (none yet — SHIPPED-INFRA module). Cloning
    /// the `Arc` is cheap; the container's three inner tables hold their
    /// own `RwLock`s so locks never cross tables.
    cross_time_state: std::sync::Arc<pancetta_qso::CrossTimeState>,
    decode_clock_hint: decode_clock_hint::SharedDecodeClockHint,

    /// hb-237: cross-sequence A7 callsign cache. Populated by the FT8
    /// decoder thread after each successful, FP-filter-accepted decode
    /// when `Ft8Config::cross_sequence_a7_enabled` is true. The cache
    /// holds the prior slot's decoded callsigns as A7 seed candidates
    /// for the next slot's opposite-parity decode. Default behavior is
    /// inert — the cache populates but no decoder consumer reads from
    /// it yet (per-seed enumeration is a follow-on; see spec ref
    /// `research/specs/spec-wsjtr-cross-sequence-a7.md`).
    cross_sequence_cache: std::sync::Arc<std::sync::RwLock<pancetta_qso::CrossSequenceCallCache>>,

    /// TUI relay OS thread handle (joined on shutdown)
    tui_relay_handle: Option<std::thread::JoinHandle<()>>,

    /// PAN-114: current clock-skew warning, written by the clock-skew
    /// monitor task (`clock_monitor.rs`) and read by the TUI relay's 2 s
    /// `PipelineHealth` tick.
    clock_skew: crate::clock_skew::ClockSkewShared,

    /// PAN-114: clock-skew monitor task. `None` until `run()` starts it, and
    /// always `None` under `--replay` / `--wav`. Aborted on shutdown.
    clock_monitor_handle: Option<JoinHandle<()>>,

    /// Current operating frequency in Hz, shared across components.
    /// Updated by the hamlib polling task; read by cqdx.io and PSKReporter
    /// to compute absolute RF frequency from audio offsets.
    operating_frequency_hz: Arc<std::sync::atomic::AtomicU64>,

    /// PAN-359: worked-station activations (callsign to POTA/SOTA reference).
    /// One book, created here because `start_qso_component` runs before the
    /// cqdx bridge is built: the bridge's spot poller fills it from cqdx.io's
    /// activation feed and the `QsoManager` reads it when it logs a QSO
    /// (ADIF `SIG` / `SIG_INFO`).
    worked_references: pancetta_qso::WorkedReferenceBook,

    /// PAN-565: the operator's never-call list. One handle, shared with the
    /// QSO manager (every named-partner open, the `CallingCq` latch and the
    /// rearm pass) and the autonomous operator. Coordinator-owned so it
    /// survives a supervised restart of either component (I35).
    never_call: pancetta_core::never_call::SharedNeverCallList,

    /// Rig split-TX dial in Hz (0 = simplex). Written by the TUI SetSplit relay,
    /// read by the QSO RF stamp (effective TX dial). RX dial stays
    /// `operating_frequency_hz`.
    split_tx_frequency_hz: Arc<std::sync::atomic::AtomicU64>,

    /// Operator-held manual TX audio offset in Hz (0 = unset / auto). Set by the
    /// TUI 'o' set-offset modal; read by the manual-call handler to place our TX
    /// offset (WSJT-X "Hold Tx Freq" style) instead of defaulting to the DX's freq.
    tx_offset_hold_hz: Arc<std::sync::atomic::AtomicU64>,

    /// Active protocol's slot length in nanoseconds (FT8 → 15e9, FT4 → 7.5e9),
    /// derived once at startup from `[rig].mode`. Read by the decode loop's
    /// parity-stamping sites (`SlotParity::of_with_period`) and the DSP thread.
    /// Held as an atomic to mirror the other shared-timing atomics; it is set
    /// once and not mutated at runtime (a live mode switch is a later task).
    active_slot_ns: Arc<std::sync::atomic::AtomicI64>,

    /// PAN-358: the one UTC slot clock, over `active_slot_ns`. Every slot
    /// consumer reads time through it, and it is the only wall-clock step
    /// detector, so a step is observed by every consumer under one epoch.
    slot_clock: pancetta_core::SlotClock,

    /// PAN-358: the latest clock event, published by the slot-clock driver
    /// task so event-driven consumers (queued-call TTL) wake on a step.
    slot_clock_events: tokio::sync::watch::Sender<Option<pancetta_core::slot_clock::ClockEvent>>,

    /// PAN-358: the slot-clock driver task. `None` until `run()` starts it
    /// (never for `--wav`); aborted on shutdown.
    slot_clock_driver_handle: Option<JoinHandle<()>>,

    /// Active digital-mode protocol (FT8 / FT4 / FT2), encoded as
    /// `pancetta_config::OperatingMode::as_u8()`. Seeded once at startup from
    /// `[rig].mode`; from this task onward it is also written by
    /// `try_switch_operating_mode` when the operator cycles mode live
    /// (Shift+M). The TX worker, DSP thread, and decode loop all poll this
    /// atomic each iteration (mirroring how they already poll the dial-freq
    /// and tier-preset atomics) so a runtime switch reaches every consumer
    /// without a restart.
    active_protocol_mode: Arc<std::sync::atomic::AtomicU8>,

    /// Active protocol's decode phase in nanoseconds (FT8 → 13e9, FT4 → 6.5e9):
    /// how far past the slot boundary the decode window is received. The decode
    /// loop subtracts this from the window-received instant to recover the
    /// containing slot's start before stamping `SlotParity`. Derived once at
    /// startup from `[rig].mode` (the same `DspTiming.decode_phase` the DSP
    /// thread uses); set once, not mutated at runtime. mode=FT8 is 13e9 ns,
    /// byte-identical to the prior hardcoded `SignedDuration::from_secs(13)`.
    active_decode_phase_ns: Arc<std::sync::atomic::AtomicI64>,

    /// Wall-clock time (ms) the most recently completed decode window spent
    /// in the budgeted decode call(s) — decoder-speed-overhaul Task 12
    /// metrics. `0` until the first window completes. Written by the FT8
    /// decode loop, read by the TUI relay's periodic `PipelineHealth` push.
    decode_last_elapsed_ms: Arc<std::sync::atomic::AtomicU64>,

    /// Whether the most recently completed decode window ran out of its
    /// [`pancetta_ft8::DecodeBudget`] before all optional work finished
    /// (decoder-speed-overhaul Task 12 metrics). Written by the FT8 decode loop, read by the TUI
    /// relay's periodic `PipelineHealth` push.
    decode_last_budget_exhausted: Arc<AtomicBool>,

    /// Operator-facing decode-effort preset (decoder-speed-overhaul
    /// Task 15), encoded via `pancetta_config::DecodeEffort::as_u8`/
    /// `from_u8`. Seeded from `[decoder].effort` at startup; from this task
    /// onward it is also the state the TUI's `e` keybinding cycles
    /// (Eco → Standard → Deep → Max → Auto → Eco) via
    /// `effort::cycle_decode_effort`, which also re-derives and publishes
    /// the new preset's budget into `decode_window`.
    current_decode_effort: Arc<std::sync::atomic::AtomicU8>,

    /// Best-known hardware tier (decoder-speed-overhaul Task 15), encoded
    /// via `pancetta_ft8::tier_probe::HardwareTier::as_u8`/`from_u8`.
    /// Mirrors `scoped_fast_path`'s "innocent until proven otherwise"
    /// convention: seeded `Fast` before the tier probe resolves, then
    /// re-seeded by `tier::initialize` on both the synchronous cache-hit
    /// path and the async probe-completion path. Read by the `e`
    /// keybinding's `CycleDecodeEffort` handler so a live cycle onto `Auto`
    /// resolves the correct tier-derived budget without re-probing.
    resolved_hardware_tier: Arc<std::sync::atomic::AtomicU8>,

    /// `true` when the shared [`remote_gateway::DisplayFeed`] bus pump is
    /// wanted by SOMEONE — the read-only `remote_gateway` component
    /// (`[network.remote_gateway].enabled`) OR the station-agent read stream
    /// (`station_agent::station_agent_active`) — and, under `--replay`
    /// ([`ApplicationCoordinator::replay_mode`]), by NOBODY: the replay gate
    /// ANDs over that whole disjunction, here and in `start_display_feed`.
    /// Cached from config at construction and re-asserted by
    /// `start_display_feed` so the
    /// display-event emit sites (decode fan-out, QSO snapshot, freq, s-meter,
    /// TX status, split) can cheaply gate their **additive** dual-destination
    /// send to `ComponentId::RemoteGateway` — when nobody needs the feed, the
    /// emit sites skip the extra clone+send entirely (the existing
    /// `→Tui`/`→Qso` sends are never touched). See `remote_gateway::relay_to_gateway`.
    display_feed_enabled: Arc<AtomicBool>,

    /// The shared bus→`ServerEvent` pump (evt_tx + rolling snapshot), started
    /// by `start_display_feed` when EITHER the localhost gateway or the
    /// station-agent read stream needs it. `None` until started (or when
    /// neither consumer is active — see `display_feed_enabled`).
    display_feed: Option<remote_gateway::DisplayFeed>,

    /// `true` when the `wsjtx_udp` companion-protocol component is enabled
    /// (`[network.wsjtx_udp].enabled`). Cached from config at construction,
    /// mirroring `display_feed_enabled`, so future additive emit sites (the
    /// decoder fan-out, QSO-logged taps) can cheaply gate their extra send
    /// to `ComponentId::WsjtxUdp` without an async config read.
    wsjtx_enabled: Arc<AtomicBool>,

    /// `true` when the coordinator is running in Fox (DXpedition operator) mode.
    /// Default `false` (standard Hound / normal operation).
    fox_mode: Arc<AtomicBool>,

    /// Maximum simultaneous caller-answer QSOs while Fox mode is engaged.
    /// Seeded from `config.fox.max_streams` at construction. The QSO
    /// component's `maybe_answer_caller` path uses this value instead of
    /// `auto_answer_max_concurrent` when `fox_mode` is set.
    fox_max_streams: Arc<AtomicUsize>,

    /// `true` while the TX worker has PTT keyed. Set by the TX worker on
    /// key/unkey; read by the hamlib polling task so SWR is only sampled while
    /// transmitting (SWR is only meaningful under forward power) and by the TUI
    /// status bar to show the live reading only during TX.
    pub(crate) ptt_active: Arc<std::sync::atomic::AtomicBool>,

    /// PAN-143: shared mutex making `ptt_active`'s and `tx_freq_mode`'s
    /// writers (the TX worker's `PttGuard::new`, the TUI-relay task's three
    /// `tx_freq_mode` stores) mutually exclusive with
    /// `pancetta_qso::QsoManager::apply_tx_offset_switch`'s recheck of those
    /// same flags — closing, not just narrowing, the residual race PAN-140
    /// round 2 found. Guards a unit value; only the mutual exclusion matters.
    /// See `docs/superpowers/specs/
    /// 2026-09-12-pan-143-ptt-shared-synchronization-design.md`.
    ///
    /// PAN-287: the TUI relay's spot-call QSY also holds it for its final
    /// `spot_call::rig_is_keyed` recheck and the `SetFrequency` enqueue, and
    /// the TUI's manual PTT toggle (`tui_relay::manual_ptt_toggle`) holds it
    /// across its keyed-level read, its last pre-PTT gates and the PTT enqueue
    /// (PAN-635), so a spot QSY can never
    /// land while PTT is keyed. Rule: never lock the
    /// autonomous operator while holding this gate — the Autonomous task holds
    /// the operator lock while its offset drain takes this gate.
    pub(crate) ptt_sync_gate: Arc<tokio::sync::Mutex<()>>,

    /// PAN-451: the QSO decode arm holds this across its stale-band check and
    /// transitions; the autonomous hop holds it from exchange read through
    /// retune. Lock order: this gate, QSO manager locks, then ptt_sync_gate.
    /// The hop waits at most one second for it.
    pub(crate) qso_transition_gate: Arc<tokio::sync::Mutex<()>>,

    /// PAN-145: synchronous relocation evidence for post-gate TX revalidation.
    pub(crate) relocation_epochs: Arc<pancetta_qso::qso_manager::TxRelocationEpochs>,

    /// PAN-73 follow-up: messages the TX worker took off its channel and has
    /// not handled yet. Owned here so a supervised worker restart keeps them.
    pub(crate) tx_requeue: tx::TxRequeue,

    /// PAN-122: the durable local TX log (`~/.pancetta/tx-log.jsonl`). Created
    /// by the first `start_transmitter_component` and reused on every
    /// supervisor restart, so the file never has two writers. `None` until then.
    pub(crate) tx_frame_log: Option<Arc<tx_log::TxFrameLog>>,

    /// PAN-567: the monthly WSJT-X style `ALL.TXT` decode and TX history.
    /// Created once by `ensure_decode_history` (the first of
    /// `start_ft8_pipeline` / `start_transmitter_component`) and shared by the
    /// decode thread and the TX worker, so the files never have two writers.
    /// Disabled under `--replay` and `[decode_history] enabled = false`.
    pub(crate) decode_history: Option<Arc<decode_history::DecodeHistory>>,

    /// Test handshake after waveform construction, immediately before the gate wait.
    #[cfg(any(test, feature = "test-harness"))]
    pub(crate) tx_before_ptt_gate: Arc<tokio::sync::Notify>,

    /// PAN-202 test seam: parks the TX worker between its last pre-PTT gate
    /// and the key-down when armed.
    #[cfg(test)]
    pub(crate) key_down_probe: Arc<tx::KeyDownProbe>,

    /// Epoch-ms timestamp of the most recent PTT-on (updated alongside
    /// `ptt_active` going true). Unlike the boolean, this survives past
    /// unkey, so the FT8 decode loop can flag a "TX-adjacent" window —
    /// the one right after we stop transmitting, not just the window
    /// during which PTT was actually keyed — when checking for
    /// TX-correlated desense (`desense.rs`).
    pub(crate) last_ptt_on_ms: Arc<std::sync::atomic::AtomicU64>,
    /// Enqueue-time PTT-off, paired with clearing ptt_active; not hardware confirmation.
    pub(crate) last_ptt_off_ms: Arc<std::sync::atomic::AtomicU64>,
    /// PAN-273: an armed `PttGuard`'s outstanding drop-fallback PTT-off.
    /// The TX worker's next key-down waits for it (see `tx::PendingPttOff`).
    pub(crate) pending_ptt_off: tx::PendingPttOff,
    /// PAN-277: producers have stopped; Hamlib may exit once its drain is empty.
    pub(crate) hamlib_drain_stop: Arc<AtomicBool>,

    /// C9 dedup anchor: the most recent dial frequency **pancetta itself
    /// commanded** (TUI `SetFrequency`, autonomous `ChangeBand`) and when.
    /// `None` until the first pancetta-initiated frequency change.
    ///
    /// The hamlib dial-poll loop uses this to distinguish an *operator dial
    /// move* (which it must tear active QSOs down for) from a frequency
    /// change **pancetta initiated** (where the TUI / autonomous site has
    /// already fired the `BandChanged` teardown — the poll must NOT
    /// double-fire when it later reads the commanded frequency back off the
    /// rig, nor on a transient old-frequency reading while the rig is still
    /// settling to the commanded value). See
    /// [`band_change_attributable_to_command`] and the poll loop in
    /// `coordinator/hamlib.rs`.
    last_freq_command: Arc<std::sync::Mutex<Option<(u64, Instant)>>>,

    /// Performance metrics
    message_count: Arc<std::sync::atomic::AtomicU64>,
    /// Last-audio-sample wall-clock timestamp as Unix epoch milliseconds
    /// (0 = no audio yet). Perf (Pass 1 / A10): was `Arc<RwLock<Option<Instant>>>`
    /// written under an async write lock on EVERY audio relay batch (the most
    /// frequent lock in the pipeline) and read only by the 30s stats log — now
    /// a lock-free atomic. Wall-clock ms is fine here: the sole reader formats a
    /// "last audio Xs ago" status string.
    last_audio_timestamp: Arc<std::sync::atomic::AtomicU64>,
    /// Wall-clock ms of the last decode-window completion (0 = never). Written
    /// once per decode window from the decoder thread and read only by the 30s
    /// stats log — a lock-free atomic (Pass-2 / A9), mirroring
    /// `last_audio_timestamp`. Replaces an `RwLock<Option<Instant>>` that the
    /// sync decoder thread had to touch via `rt.block_on` each window.
    last_decode_timestamp: Arc<std::sync::atomic::AtomicU64>,

    /// `true` when the resolved TX OUTPUT device fell back to the system
    /// default rather than an explicit rig CODEC (the classic "PTT keys, audio
    /// on speakers" misconfig). Set by the audio thread once at start; read by
    /// the TUI relay to drive a persistent station-panel badge.
    audio_output_default: Arc<AtomicBool>,

    /// PAN-115 TX hard-mute input: `true` = the audio OUTPUT device is healthy
    /// **or not monitored** (`--no-audio`, stub audio, replay). The real audio
    /// thread stores `false` before it starts and only `true` after observing
    /// output callbacks within the last 2 s (`OutputWatchdog`); it goes `false`
    /// again on an output stream error, a 2 s callback stall, or the thread
    /// exiting. Read by `tx_hard_mute_reason`.
    pub(crate) audio_output_alive: Arc<AtomicBool>,

    /// Receive-audio health: `true` while audio batches reach the DSP stage.
    /// Written by the real-device audio relay (`false` after 2 s without a
    /// batch) and the `--replay` feeder; stays `false` until audio flows and
    /// for the whole run under `--no-audio`. Read by the TUI relay, the
    /// headless status drain and (PAN-564) the station health alerts.
    pub(crate) health_audio_alive: Arc<AtomicBool>,

    /// PAN-564 (I50): the station health alert state machine (holds, open
    /// alerts, dedupe stamps). Owned here, not by the Autonomous task, so a
    /// restarted task keeps its open alerts. Locked only in that task's
    /// 250 ms arm, never across an `.await`.
    health_watch: Arc<std::sync::Mutex<alerts::health::HealthWatch>>,

    /// PAN-295 display-only: `true` while the output is stalled and the
    /// real audio thread's next automatic output reopen was refused by its
    /// rolling budget (3 per 10 min). Never a TX-gate input; stays `false`
    /// under `--no-audio`, stub audio and replay.
    pub(crate) audio_output_reopen_exhausted: Arc<AtomicBool>,

    /// Latched true when the configured audio INPUT device was not found and
    /// capture fell back to another device — RX-side mirror of
    /// `audio_output_default`. Drives a persistent TUI badge via the relay.
    audio_input_fallback: Arc<AtomicBool>,
    audio_input_generation: Arc<std::sync::atomic::AtomicU64>,

    /// PAN-89: latched `true` when a Hamlib teardown could not force PTT off
    /// and retained the PTT watchdog as an orphan (the "watchdog retained"
    /// diagnostic in `hamlib::teardown_hamlib`), or (PAN-272) when the
    /// Hamlib command loop's `SetPtt { state: false }` fails while the PTT
    /// watchdog tracker is armed, so the watchdog keeps retrying the unkey.
    /// Cleared only by a
    /// rig-confirmed PTT-off, via `hamlib::confirm_ptt_off`: teardown's
    /// successful PTT-off, the startup `set_ptt(Off)`, the PTT watchdog's
    /// forced off and the command loop's `SetPtt { state: false }`. Orphan
    /// release does NOT clear it (a replacement watchdog is not a confirmed
    /// unkey). Read by the TUI relay's readiness snapshot
    /// (`readiness::ReadinessSources`). Display-only: it never gates TX.
    pub(crate) ptt_off_unconfirmed: Arc<AtomicBool>,
    /// PAN-89: count of rig-confirmed PTT-offs (`hamlib::confirm_ptt_off`).
    /// Teardown snapshots it before its PTT-off attempts so a confirmation
    /// from the still-running watchdog is not overwritten by the failure
    /// latch (`hamlib::latch_ptt_off_unconfirmed_unless_confirmed_since`).
    pub(crate) ptt_off_confirmations: Arc<std::sync::atomic::AtomicU64>,

    /// PAN-89: the supervisor's degraded-components summary
    /// (`health::degraded_summary`), `None` when nothing has failed. Written
    /// by the health monitor (`health::start_health_monitor`) on every tick;
    /// read by the TUI relay's readiness snapshot
    /// (`readiness::ReadinessSources`). A std mutex, not the tokio
    /// `component_status` lock, so the relay's OS thread can read it.
    pub(crate) degraded_summary: Arc<std::sync::Mutex<Option<String>>>,

    /// PAN-57: the one process-wide pending-upload worker for ClubLog, QRZ
    /// Logbook, eQSL and cqdx.io uploads. Started by the first
    /// `start_qso_component` that has an upload destination and reused on
    /// every Qso restart, so the queue file never has two writers.
    pub(crate) upload_outbox: Option<upload_outbox::UploadOutboxHandle>,

    /// PAN-57: the upload worker's task, awaited by `shutdown` so runtime
    /// teardown never cancels it while it drains and saves the queue.
    pub(crate) upload_outbox_task: Option<tokio::task::JoinHandle<()>>,

    /// PAN-344: process-wide registry of explicit per-QSO upload results,
    /// registered at completion and updated by the upload worker's result
    /// paths. Snapshotted by the TUI relay on its health tick.
    pub(crate) qso_upload_statuses: qso_upload_status::SharedUploadStatusRegistry,
    /// PAN-569: the display-only PSKReporter heard-by snapshot, written by
    /// the heard-by task and read by the TUI relay (I49).
    pub(crate) heard_by: heard_by::SharedHeardBy,
    /// PAN-575: the LoTW activity task's published table (display only).
    pub(crate) lotw_shared: lotw_activity::SharedLotwTable,
    /// PAN-575: the read-only marker lookup the full-screen TUI gets.
    pub(crate) lotw_lookup: Option<lotw_activity::LotwRecentLookup>,
    /// PAN-575: where the LoTW activity cache lives (I42).
    pub(crate) lotw_data_dir: std::path::PathBuf,
    /// PAN-569: wakes the heard-by task when the operator opens the view.
    pub(crate) heard_by_refresh: Arc<tokio::sync::Notify>,
    qso_logged: qso_logged::QsoLoggedRelay,
    /// PAN-274: every ADIF subscriber this process started, and the signal that
    /// asks them to finish. Shared with each Qso start, so a supervisor restart
    /// registers with the same holder. `shutdown` stops and waits for them.
    pub(crate) adif_subscribers: qso::AdifSubscribers,

    /// PAN-57: the upload worker's readiness view, read by the TUI relay's
    /// readiness snapshot (`readiness::ReadinessSources`). A std mutex for
    /// the same reason as `degraded_summary`.
    pub(crate) upload_health: Arc<std::sync::Mutex<upload_outbox::UploadHealth>>,

    /// Command channel into the dedicated audio thread for **live device
    /// switching**. The TUI `SelectDevice` handler sends an
    /// [`AudioReopenRequest`](crate::coordinator::audio::AudioReopenRequest)
    /// here; the audio thread tears down and rebuilds the cpal stream(s) on the
    /// new device(s) without a restart and reports success/failure back over the
    /// request's oneshot. `None` until the real (non-stub) audio thread has been
    /// started; absent in stub/`--no-audio` modes (where live switching is a
    /// no-op the handler reports to the operator).
    audio_reopen_tx:
        Option<crossbeam_channel::Sender<crate::coordinator::audio::AudioReopenRequest>>,

    /// PAN-59 live rig-config-switch request channel. The TUI
    /// command-relay task (`tui_relay.rs`) only holds cloned `Arc`/channel
    /// handles, never `&mut ApplicationCoordinator` — Hamlib's reconnect
    /// (`teardown_hamlib`/`start_hamlib_component`) needs `&mut self`, so
    /// the request routes through here into `run_main_loop`, the only place
    /// already holding `&mut self` in a loop. The sender always exists (also
    /// in replay mode, which starts no Hamlib) so `tui_relay.rs`'s
    /// command-relay task can clone it.
    pub(crate) hamlib_reconnect_tx:
        tokio::sync::mpsc::Sender<crate::coordinator::hamlib::HamlibReconnectRequest>,
    hamlib_reconnect_rx:
        Option<tokio::sync::mpsc::Receiver<crate::coordinator::hamlib::HamlibReconnectRequest>>,

    /// Rig connection state for the TUI badge. Encodes
    /// [`crate::coordinator::hamlib::RigConnState`] via `as_u8`/`from_u8`.
    /// Written by the hamlib connect/poll loop, read by the TUI relay.
    rig_conn_state: Arc<std::sync::atomic::AtomicU8>,

    /// hb-216 S2 — scoped-fast-path activation flag. Seeded from
    /// `PANCETTA_SCOPED_FAST_PATH` env var at startup; rewritten by the
    /// hardware-tier probe (background) when it lands. The FT8 hot loop
    /// reads this with a relaxed load each window iteration in lieu of
    /// the prior env-var probe.
    pub(crate) scoped_fast_path: Arc<AtomicBool>,

    /// hb-216 S2 / PAN-164 — the per-window decode budget (milliseconds,
    /// `0` = the protocol ceiling; decoder-speed-overhaul Task 12) and the
    /// decoder config derived with it, published together as ONE
    /// [`DecodeWindowConfig`] behind one lock. Seeded at startup from
    /// `[decoder]` (assuming `HardwareTier::Fast`), re-published by
    /// `tier::initialize` once the real tier resolves, by the TUI effort
    /// cycle and (protocol only) by `try_switch_operating_mode`. The FT8
    /// thread reads it with ONE `try_read()` per window, so the budget and
    /// the decoder fields it uses always come from the same publish, and
    /// rebuilds its decoder when a `DecoderRebuildKey` field changes.
    pub(crate) decode_window: Arc<RwLock<DecodeWindowConfig>>,

    /// Budget override resolved with the restored effort at construction.
    startup_decode_budget_override: Option<u64>,

    /// Non-fatal config-load warnings (e.g. a `pancetta.toml` that existed but
    /// failed to parse and was silently reverted to defaults). Surfaced to the
    /// TUI as an error banner at startup so the operator is never left guessing
    /// why their callsign/audio came up as defaults. Empty on a clean load.
    pub(crate) config_warnings: Vec<String>,

    /// Set of QSO ids (uppercased strings) whose TX is currently *live* —
    /// i.e. the QSO is in a non-terminal active state (or within the brief
    /// post-completion grace window during which its final 73 is still
    /// allowed out). Maintained by the QSO component from the QsoEvent
    /// stream; read by the TX worker, which refuses to key PTT for a
    /// `TransmitRequest` whose `qso_id` is no longer present.
    ///
    /// This is the core defense against the "stale TX keeps transmitting
    /// after a QSO ends" bug: superseding / cancelling / completing a QSO
    /// changes its state but does NOT purge requests already sitting in the
    /// TX path. The TX worker dropping inactive-QSO requests at key-time
    /// closes that gap. Requests with `qso_id == None` (manual free-text,
    /// tune, test-TX) are never gated by this set.
    pub(crate) active_tx_qsos: Arc<std::sync::RwLock<HashSet<String>>>,
    /// PAN-76: canonical keys (`active_tx_qso_key`) of QSOs Fox mode opened —
    /// the Fox CQ `SetFoxMode { on: true }` starts, and every caller
    /// `maybe_answer_caller` answers while `fox_mode` is set. Written only by
    /// the QSO component; entries leave at the same points as
    /// `active_tx_qsos` (including the 45 s completed grace). Read by the TX
    /// worker so turning Fox mode off never truncates the Hound exchanges it
    /// already admitted: the coalescer keeps Fox-admitted streams first and
    /// raises its cap to the number actually present, and mid-TX supersede
    /// keeps their bundle intact.
    pub(crate) fox_admitted_qsos: Arc<std::sync::RwLock<HashSet<String>>>,
    /// FQ-F3: active QSO id -> its current TX audio-offset frequency (Hz).
    /// Maintained by the SAME QSO-event-forwarding task, at the SAME
    /// insert/remove points (including the 45s completed-grace window), as
    /// `active_tx_qsos` above — so the two stay consistent. Read each tick
    /// by the autonomous component's slot loop and synced (bulk-replace)
    /// into `AutonomousOperator`'s own-frequency registry via
    /// `set_own_frequencies`, so the smart frequency allocator's
    /// own-frequency-separation criterion (-50 penalty near an active QSO's
    /// real offset) can actually fire — before this field existed, that
    /// registry was permanently empty because `register_qso_frequency` /
    /// `release_qso_frequency` were only ever called from unit tests, never
    /// from production wiring (the `AutonomousOperator` instance lives
    /// entirely inside `coordinator/autonomous.rs`'s own task and was never
    /// reachable from this file's QSO-event task).
    pub(crate) active_tx_offsets: Arc<std::sync::RwLock<HashMap<String, f64>>>,
    /// Newest transmit intent per QSO (see [`LatestTxIntent`]). Written by
    /// the QSO component as it forwards each `MessageToSend`; read by the TX
    /// worker at key-time to pivot to the freshest message for the QSO.
    pub(crate) latest_tx_intent: Arc<std::sync::RwLock<HashMap<String, LatestTxIntent>>>,
    /// Shared remote-TX arm gate. The FINAL TX authority for
    /// remote-originated (`TxOrigin::Remote`) transmit requests: the TX worker
    /// checks `tx_permitted(now_ms, channel)` — for the channel the request
    /// originated on — before keying PTT for any remote request and drops it
    /// (fail-closed) if not permitted. Seeded at startup with PER-CHANNEL
    /// local operator consent (PAN-98): the station-agent channel's from
    /// `[network.station_agent].remote_tx_enabled`, the WSJT-X UDP channel's
    /// from `[network.wsjtx_udp] enabled && allow_tx_initiation` (both default
    /// OFF); one channel's consent never satisfies the other's. Local TX never
    /// consults it.
    pub(crate) remote_tx_arm: Arc<std::sync::Mutex<pancetta_agent::arm::ArmState>>,
    /// The station-agent audit log, shared so more than just
    /// `run_session_loop`'s own `ArmContext` can append to it — notably the
    /// TX worker (`tx.rs`), which appends `AuditKind::TxDenied` when the
    /// remote-TX arm gate drops a request (dispensa Q-0051 Phase B). Cheap
    /// to construct unconditionally at startup (`AuditLog` is just a
    /// `PathBuf`, no I/O until `append()`), so this is a single source of
    /// truth even when the station agent itself never starts.
    pub(crate) audit_log: pancetta_agent::audit::AuditLog,

    /// `QsoEvent` broadcast receiver for the WSJT-X UDP component
    /// (`start_wsjtx_udp_component`, started later in the boot sequence than
    /// `start_qso_component`). `start_qso_component` constructs `QsoManager`
    /// synchronously (before spawning its task) specifically so it can call
    /// `.subscribe()` and populate this field right there — no channel or
    /// handoff is needed because `run()` `.await`s `start_qso_component`
    /// before `start_wsjtx_udp_component`, so this field is always already
    /// populated by the time the latter reads it. `start_wsjtx_udp_component`
    /// takes it with `Option::take`; documented as `None` afterward mainly so
    /// a hypothetical future re-invocation of that method (there is none
    /// today) would see an empty field rather than silently re-subscribing.
    pub(crate) wsjtx_qso_events_rx:
        Option<tokio::sync::broadcast::Receiver<pancetta_qso::QsoEvent>>,

    /// A cheap clone of the live `QsoManager` handle, stored so the task
    /// supervisor (health.rs) can enumerate in-flight QSOs and surface them
    /// as `QsoFailed{SupervisorRestart}` after the Qso component's task
    /// dies -- `QsoManager::clone()` shares the same
    /// `Arc<RwLock<..>>`-backed QSO map, so this stays valid and readable
    /// even after the original task that constructed it has panicked.
    /// Populated by `start_qso_component`, overwritten on every (re)start.
    pub(crate) qso_manager_for_supervisor: Option<pancetta_qso::QsoManager>,

    /// PAN-72 critical-finding fix: a `watch` channel mirroring
    /// `qso_manager_for_supervisor`'s latest value, so an *independently
    /// spawned, long-lived* task (the Autonomous task's own `tokio::spawn`,
    /// which is NOT respawned when only the Qso component restarts) can
    /// observe the CURRENT `QsoManager` on every tick instead of a plain
    /// `Option<QsoManager>` clone captured once at its own spawn time.
    /// `health.rs`'s supervisor doesn't need this: it runs inline with
    /// `&mut self` in the single un-spawned coordinator loop, so
    /// `self.qso_manager_for_supervisor` is always already fresh there.
    /// `start_qso_component` calls `.send_replace()` on this alongside every
    /// `qso_manager_for_supervisor` assignment (qso.rs); a consumer calls
    /// `.subscribe()` once at its own spawn time and `.borrow().clone()`
    /// fresh each tick -- `subscribe()` always seeds the new `Receiver`
    /// with whatever value was most recently *stored*, so this is correct
    /// regardless of whether the Qso or Autonomous component starts first.
    /// `send_replace` (never plain `send`) is load-bearing: this channel is
    /// constructed below with `watch::channel(None).0`, dropping the initial
    /// `Receiver`, and `run()` starts the Qso component before the Autonomous
    /// one -- `send` would see `receiver_count() == 0` and discard the value
    /// instead of storing it, leaving every later subscriber seeded `None`.
    pub(crate) qso_manager_watch: tokio::sync::watch::Sender<Option<pancetta_qso::QsoManager>>,

    /// PAN-287: the Autonomous task's `AutonomousOperator`, published by
    /// `start_autonomous_component` on every (re)start, so the TUI relay's
    /// spot call can ask the frequency allocator for a TX offset and clear its
    /// old-band data after a commanded QSY. `None` until the Autonomous
    /// component starts (or when it is config-disabled). `send_replace`
    /// (never plain `send`) is load-bearing for the same zero-receiver reason
    /// as `qso_manager_watch` above: this channel is constructed with
    /// `watch::channel(None).0`, dropping the initial `Receiver`, so `send`
    /// would discard the value instead of storing it.
    pub(crate) autonomous_operator_watch: tokio::sync::watch::Sender<
        Option<Arc<tokio::sync::Mutex<pancetta_qso::AutonomousOperator>>>,
    >,

    /// PAN-42: `true` once the QSO component's task has finished its startup
    /// worked-history seed and is about to drain `ComponentId::Qso` (or has
    /// exited without getting there). The `--replay` feeder
    /// (`replay.rs`) waits on this before its slot-boundary pre-roll, so
    /// replayed audio never reaches the decoder while the QSO engine is
    /// still rebuilding history from a large `qsos.adi`. Written only through
    /// `replay::QsoConsumerReadyGuard` (released on every exit path); never
    /// reset to `false`, so a Qso restart does not re-gate a running feed.
    /// `send_replace` semantics for the same zero-receiver reason as
    /// `qso_manager_watch` above.
    pub(crate) qso_consumer_ready: tokio::sync::watch::Sender<bool>,
}

impl Drop for ApplicationCoordinator {
    fn drop(&mut self) {
        if let Some(child) = self.rigctld_process.take() {
            let pid = child
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .id();
            eprintln!("Pancetta: killing managed rigctld (PID {pid})");
            ptt_line::kill_managed_rigctld(&child);
        }
    }
}

/// Coordinator configuration
#[derive(Debug, Clone)]
pub struct CoordinatorConfig {
    /// Component startup timeout
    pub startup_timeout: Duration,

    /// Component shutdown timeout
    pub shutdown_timeout: Duration,

    /// Health check interval
    pub health_check_interval: Duration,

    /// Message bus buffer size
    pub message_buffer_size: usize,

    /// Maximum concurrent tasks
    pub max_concurrent_tasks: usize,
}

impl Default for CoordinatorConfig {
    fn default() -> Self {
        Self {
            startup_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(10),
            health_check_interval: Duration::from_secs(5),
            message_buffer_size: 10000,
            max_concurrent_tasks: 100,
        }
    }
}

/// Component health status (coordinator-level)
#[derive(Debug, Clone)]
pub struct ComponentHealth {
    pub component_id: ComponentId,
    pub is_healthy: bool,
    pub last_heartbeat: Instant,
    pub error_count: u32,
    pub message_count: u64,
    pub avg_latency_ms: f64,
}

/// State of a component as tracked by the health monitor
#[derive(Debug, Clone, PartialEq)]
pub enum ComponentState {
    /// Component is running normally
    Running,
    /// Component has failed (with error description)
    Failed(String),
    /// Component was never started or is disabled
    NotStarted,
}

impl std::fmt::Display for ComponentState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ComponentState::Running => write!(f, "Running"),
            ComponentState::Failed(msg) => write!(f, "Failed: {}", msg),
            ComponentState::NotStarted => write!(f, "NotStarted"),
        }
    }
}

/// PAN-611: recovery state for a managed rigctld child that exited
/// mid-session. See `ApplicationCoordinator::recover_dead_managed_rigctld`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ManagedRigctldRecovery {
    /// The exit of the current child has been logged; repeated health ticks
    /// against the same dead child stay quiet. Cleared when a respawn is
    /// dispatched, so the next child's exit gets its own WARN.
    pub(crate) warned: bool,
    /// The shared Hamlib restart budget refused a respawn: rig control is
    /// reported failed and no further automatic attempt follows until an
    /// explicit reconnect (re-applying the rig) succeeds.
    pub(crate) exhausted: bool,
}

/// Per-component status tracked by the coordinator health monitor
#[derive(Debug, Clone)]
pub struct ComponentStatus {
    pub state: ComponentState,
    pub last_seen: Instant,
    pub error_count: u32,
}

impl ComponentStatus {
    fn new_running() -> Self {
        Self {
            state: ComponentState::Running,
            last_seen: Instant::now(),
            error_count: 0,
        }
    }
}

/// Criticality level of a component -- determines shutdown behavior on failure
#[derive(Debug, Clone, Copy, PartialEq)]
enum ComponentCriticality {
    /// Application can continue without this component
    NonCritical,
    /// Component failure should be logged prominently but app continues
    Important,
}

fn component_criticality(id: ComponentId) -> ComponentCriticality {
    match id {
        ComponentId::Ft8Decoder => ComponentCriticality::Important,
        ComponentId::Audio => ComponentCriticality::NonCritical,
        ComponentId::Dsp => ComponentCriticality::Important,
        _ => ComponentCriticality::NonCritical,
    }
}

/// How the supervisor should react when a component's task dies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RestartPolicy {
    /// Re-invoke the component's `start_*` method after backoff, up to the
    /// shared retry budget (Task 3).
    Restartable,
    /// Never auto-restart; log and leave `Failed` (today's behavior).
    DegradeOnly,
    /// Unrecoverable in-process (e.g. a native C abort); document the
    /// external OS-supervisor as the backstop. Treated identically to
    /// `DegradeOnly` by the supervisor loop — the distinction is purely
    /// for the log message and for future extension, not behavior.
    FatalAbort,
}

/// Per-component restart policy (spec: docs/superpowers/specs/2026-07-25-task-supervision-design.md §4.1).
/// Default for anything not listed is `DegradeOnly` (today's behavior) —
/// this is the safety net: a component only gets auto-restarted if it's
/// explicitly classified `Restartable` here.
pub(crate) fn component_restart_policy(id: ComponentId) -> RestartPolicy {
    match id {
        ComponentId::Autonomous
        | ComponentId::DxCluster
        | ComponentId::PskReporter
        | ComponentId::RemoteGateway
        | ComponentId::Qso
        | ComponentId::Dsp
        | ComponentId::Ft8Decoder
        | ComponentId::Hamlib
        | ComponentId::StationAgent
        | ComponentId::Ft8Transmitter => RestartPolicy::Restartable,
        // Audio device recovery happens inside AudioManager; restarting the
        // relays would compete for the same device and lose rollback state.
        ComponentId::Audio => RestartPolicy::DegradeOnly,
        // Owns the terminal; restart is awkward — degrade + notify.
        ComponentId::Tui => RestartPolicy::DegradeOnly,
        // Never a real task-handle target for this supervisor.
        ComponentId::Config | ComponentId::Coordinator => RestartPolicy::DegradeOnly,
        // Companion protocol integration; not critical for autonomous operation.
        ComponentId::WsjtxUdp => RestartPolicy::DegradeOnly,
        // Display-only WSJT-X decodes (PAN-434); a restart would need a
        // socket rebind, so the listener degrades and is reported instead.
        ComponentId::WsjtxDecodeListener => RestartPolicy::DegradeOnly,
        // Display-only PSKReporter heard-by query (PAN-569). A restart would
        // build a fresh client that has forgotten its five-minute floor, so
        // it degrades and is reported instead.
        ComponentId::PskReporterHeardBy => RestartPolicy::DegradeOnly,
        // Display-only LoTW activity refresh (PAN-575). A restart reads the
        // same mtimes, so the weekly floor survives; it degrades and is
        // reported instead.
        ComponentId::LotwActivity => RestartPolicy::DegradeOnly,
    }
}

impl ApplicationCoordinator {
    pub(crate) fn init_decode_handles(&mut self) {
        if self.decode_handles.is_none() {
            self.decode_handles = Some(pipeline::DecodePipelineHandles::new());
        }
    }

    pub(crate) fn decode_handles(&self) -> Result<&pipeline::DecodePipelineHandles> {
        self.decode_handles.as_ref().ok_or_else(|| {
            anyhow::anyhow!("decode handles not initialized -- start_pipeline() must run first")
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QsoDropScope {
    All,
    RemoteOnly,
}

pub(crate) fn qso_drop_for(
    id: ComponentId,
) -> Option<(QsoDropScope, pancetta_qso::QsoFailureReason)> {
    use pancetta_qso::QsoFailureReason as R;
    match id {
        ComponentId::Qso => Some((QsoDropScope::All, R::SupervisorRestart)),
        ComponentId::Hamlib | ComponentId::Audio => {
            Some((QsoDropScope::All, R::ComponentCrash(id.to_string())))
        }
        ComponentId::StationAgent => {
            Some((QsoDropScope::RemoteOnly, R::ComponentCrash(id.to_string())))
        }
        ComponentId::Ft8Transmitter
        | ComponentId::Dsp
        | ComponentId::Ft8Decoder
        | ComponentId::Tui
        | ComponentId::Config
        | ComponentId::Coordinator
        | ComponentId::DxCluster
        | ComponentId::PskReporter
        | ComponentId::RemoteGateway
        | ComponentId::Autonomous
        | ComponentId::WsjtxUdp
        | ComponentId::WsjtxDecodeListener
        | ComponentId::PskReporterHeardBy
        | ComponentId::LotwActivity => None,
    }
}

/// Human-readable degradation message for a failed component
fn degradation_message(id: ComponentId) -> &'static str {
    match id {
        ComponentId::Audio => "Audio disconnected -- no RX/TX until reconnected",
        ComponentId::Hamlib => "Rig control lost -- PTT safety defaulting to OFF",
        ComponentId::DxCluster => "DX cluster disconnected -- continuing without spots",
        ComponentId::Ft8Decoder => "FT8 decoder crashed -- no decoding until restart",
        ComponentId::Dsp => "DSP pipeline failed -- audio processing halted",
        ComponentId::PskReporter => "PSKReporter upload failed -- spots not being reported",
        ComponentId::Qso => "QSO manager failed -- contact logging unavailable",
        ComponentId::Ft8Transmitter => "FT8 transmitter failed -- TX disabled",
        ComponentId::Autonomous => "Autonomous operator failed -- manual operation only",
        ComponentId::RemoteGateway => {
            "Remote gateway failed -- remote operation unavailable until restart"
        }
        ComponentId::StationAgent => "Remote-TX security agent lost -- remote TX disarmed",
        ComponentId::WsjtxDecodeListener => {
            "WSJT-X decode listener stopped -- no WSJT-X decodes until restart"
        }
        ComponentId::PskReporterHeardBy => {
            "PSKReporter heard-by stopped -- heard-by view not updating until restart"
        }
        ComponentId::LotwActivity => {
            "LoTW activity stopped -- recent-upload markers not updating until restart"
        }
        _ => "Component failed",
    }
}

impl ApplicationCoordinator {
    /// Select the config source that receives live TX drive updates.
    pub fn set_tx_drive_config_path(&mut self, path: PathBuf) {
        self.tx_drive_config_path = path;
    }

    /// PAN-571: select the plain, line-by-line front end (`--plain`) instead
    /// of the full-screen TUI. It is spawned at the same site with the same
    /// message stream, command channel and presence atomic, so every gate
    /// applies unchanged. Has no effect with `--headless`.
    pub fn set_plain_front_end(&mut self, plain: bool) {
        self.plain_front_end = plain;
    }

    /// Create a new application coordinator
    // rationale: the coordinator constructor takes many independent dependencies;
    // a builder/params struct would relocate the same fields without simplifying.
    #[allow(clippy::too_many_arguments)]
    pub async fn new(
        config: Config,
        audio_device: Option<String>,
        no_audio: bool,
        headless: bool,
        wav_path: Option<PathBuf>,
        replay_path: Option<PathBuf>,
        test_tx: Option<String>,
        test_tx_offset: f64,
        shutdown_signal: Arc<AtomicBool>,
        config_warnings: Vec<String>,
        config_path: PathBuf,
        config_write_is_toml: bool,
        pancetta_home: Option<PathBuf>,
    ) -> Result<Self> {
        let span = span!(Level::INFO, "coordinator_init");
        let _enter = span.enter();

        info!("Initializing Application Coordinator");

        let id = uuid::Uuid::new_v4();
        let tx_drive = Arc::new(tx_drive::TxDrive::from_config(&config));
        let startup_time = Instant::now();

        // Create message bus with high-performance configuration
        let coordinator_config = CoordinatorConfig::default();
        let message_bus = MessageBus::new(coordinator_config.message_buffer_size)?;
        let mock_requested = std::env::var("PANCETTA_MOCK_RIG")
            .map(|value| value.eq_ignore_ascii_case("true") || value == "1")
            .unwrap_or(false);
        message_bus.data_mode.configure(
            config.rig.interface.enabled && !mock_requested && config.rig.data_mode.is_some(),
        );
        let vox_audio_keyed = rig_control_off::vox_opt_in(&config.rig, replay_path.is_some());
        // PAN-617: plain rig-off (no `PANCETTA_MOCK_RIG`, no `--test-tx`)
        // mutes TX so a VOX-keyed interface never hears transmit audio.
        message_bus
            .rig_control_off
            .configure(rig_control_off::rig_control_off_mutes(
                config.rig.interface.enabled,
                mock_requested,
                test_tx.as_deref(),
                // PAN-618: explicit VOX keys on audio with a hand-set dial.
                vox_audio_keyed,
            ));

        // Cache the display-feed-wanted flag before `config` is moved into the
        // Arc<RwLock> — the additive dual-destination emit sites read this
        // atomic to gate their (cheap, additive) sends to the shared display
        // feed. Computed with the SAME `station_agent::station_agent_active`
        // predicate `start_display_feed` uses, so this early snapshot (read by
        // components started before `start_display_feed` runs, e.g. hamlib/qso)
        // already agrees with the value `start_display_feed` re-asserts later —
        // including the `--replay` gate, which `start_display_feed` ANDs over
        // the WHOLE disjunction (no consumer may start the pump under replay),
        // so this early snapshot never briefly claims a feed a replay run will
        // never have.
        let display_feed_enabled_init = replay_path.is_none()
            && (config.network.remote_gateway.enabled
                || station_agent::station_agent_active(
                    &config.network.station_agent,
                    &config.network.cqdx,
                ));
        let display_feed_enabled = Arc::new(AtomicBool::new(display_feed_enabled_init));
        // Snapshot the wsjtx_udp enabled flag before `config` is moved into
        // the Arc<RwLock> — mirrors `display_feed_enabled_init` above.
        let wsjtx_enabled_init = config.network.wsjtx_udp.enabled;
        // Snapshot the LOCAL remote-TX consent before config is moved into the
        // Arc<RwLock>. The shared remote-TX arm tracks consent PER CHANNEL
        // (PAN-98), each seeded only from that channel's own settings (both
        // default OFF, so remote TX can never be permitted unless the operator
        // opts in on that channel):
        // - station-agent channel: `[network.station_agent].remote_tx_enabled`;
        // - WSJT-X UDP channel: `[network.wsjtx_udp] enabled &&
        //   allow_tx_initiation`.
        // Neither channel's consent ever satisfies the other's gate.
        //
        // The wsjtx bit is additionally gated on `enabled`: when the component
        // is disabled there is no Reply-handling code path at all, so consent
        // from a disabled component's flag is pure risk with no functional
        // benefit. `enabled && allow_tx_initiation` equals
        // `allow_tx_initiation` whenever `enabled` is already true.
        let station_agent_tx_consent_init = config.network.station_agent.remote_tx_enabled;
        let wsjtx_allow_tx_initiation_init =
            wsjtx_enabled_init && config.network.wsjtx_udp.allow_tx_initiation;
        // Snapshot the audit log path before config is moved into the
        // Arc<RwLock> — mirrors the other "snapshot before move" fields
        // above. Constructed unconditionally (cheap, no I/O until the first
        // `append()`) so the TX worker and the station agent share one
        // `AuditLog` instead of each building their own (dispensa Q-0051
        // Phase B).
        let audit_log_init = pancetta_agent::audit::AuditLog::new(
            config
                .network
                .station_agent
                .audit_log_path
                .clone()
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| {
                    pancetta_agent::audit::audit_path_in(&pancetta_core::data_dir::current())
                }),
        );
        // Snapshot fox.max_streams before config is moved into the Arc<RwLock>.
        // The QSO component reads this to cap concurrent caller-answer QSOs
        // while Fox mode is engaged.
        let fox_max_streams_init = config.fox.max_streams;

        // PAN-270: resolve the operator's last-session TX-frequency mode and
        // decode-effort choice BEFORE the decode window, the effort atomic,
        // and the TX-mode atomic are seeded, so the first decode slot and
        // the first TUI frame already run at the restored values. Restoring
        // here — before anything is shared — needs no lock discipline and
        // keeps the PAN-164 atomic-publish invariant intact for free. The
        // `pancetta_home` parameter seeds `pancetta_home_override` below so
        // replay/tx-log behavior is unchanged, and gives tests an isolated
        // temp home (production passes `None` → the real home directory).
        let session_state_path = session_state::session_state_path(pancetta_home.as_deref());
        let session_startup = session_state::resolve(
            config.decoder.effort,
            &config.ui.waterfall,
            match session_state_path.as_deref() {
                Some(path) => session_state::load(path),
                None => session_state::SessionLoad::Missing,
            },
        );
        tx_drive.restore_map(&session_startup.record.tx_drive_by_band);
        let session_report = session_state::startup_report(&session_startup);
        if let Some(reason) = &session_startup.ignored_reason {
            warn!("Session: saved choices ignored ({reason}); using defaults");
        }
        // A superseding config edit (decode effort, or a PAN-389 waterfall
        // palette/gain) drops that saved choice: rewrite the file now,
        // best-effort, so the NEXT restart compares against the config value
        // that actually won.
        if session_startup.needs_rewrite() {
            if let Some(path) = session_state_path.as_deref() {
                if let Err(e) = session_state::save(path, &session_startup.record) {
                    warn!(
                        "Session: failed to rewrite {} after the config superseded a saved choice: {e}",
                        path.display()
                    );
                }
            }
        }
        if let Some(status) = &session_report.status {
            info!("{status}");
        }

        // Snapshot [decoder] before config is moved into the Arc<RwLock>
        // (decoder-speed-overhaul Task 14). `effort` + an optional explicit
        // `budget_ms` override drive the decode budget published into
        // `decode_window` below; `budget_ms` always wins over the preset when set.
        // PAN-270: the effective effort is the session-resolved value, and a
        // RESTORED live effort choice ignores the config `budget_ms` override
        // — the same live-choice semantics `effort::cycle_decode_effort` has
        // (an operator preset beats a static budget override). When the
        // config value is in effect (no saved choice, or a superseding config
        // edit) the override still applies.
        let decoder_effort_init = session_startup.decode_effort;
        let decoder_budget_override_init = if session_startup.restored_decode_effort.is_some() {
            None
        } else {
            config.decoder.budget_ms
        };

        // Derive the active protocol's slot length from [rig].mode before
        // config is moved into the Arc<RwLock>. The config validator already
        // rejected an unknown mode at load time; an Err here would only mean a
        // mode validated-then-mutated, so we fall back to FT8 timing rather
        // than failing coordinator init.
        let active_operating_mode = match config.rig.operating_mode() {
            Ok(mode) => mode,
            Err(e) => {
                warn!("invalid [rig].mode ({e}); defaulting to FT8");
                pancetta_config::OperatingMode::Ft8
            }
        };
        let active_protocol = protocol_from_mode(active_operating_mode);
        let active_slot_ns_init = active_protocol.slot_ns();
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(active_slot_ns_init));
        let slot_clock = pancetta_core::SlotClock::system(active_slot_ns.clone());
        // Decode phase (ns) the parity-stamping sites subtract to recover the
        // slot start — same value the DSP thread derives (FT8 → 13e9).
        let active_decode_phase_ns_init = derive_dsp_timing(
            &pancetta_ft8::ProtocolParams::from_protocol(active_protocol),
        )
        .decode_phase
        .as_nanos_i64()
        .unwrap_or(13_000_000_000);
        info!(
            "Active digital mode: {} (slot {} ns, decode phase {} ns)",
            active_protocol, active_slot_ns_init, active_decode_phase_ns_init
        );

        let autonomous_config_enabled = Arc::new(AtomicBool::new(config.autonomous.enabled));
        // PAN-565: the one never-call list handle, built from the loaded
        // config before any component starts.
        let never_call = pancetta_core::never_call::shared(config.never_call.list());
        let tx_late_max_ms_live = Arc::new(std::sync::atomic::AtomicU64::new(
            config.station.tx_late_max_ms,
        ));

        // Wrap config in Arc<RwLock> for hot-reloading
        let recent_failure_window =
            Duration::from_secs(config.autonomous.recent_failure_window_secs);
        let config = Arc::new(RwLock::new(config));

        // hb-216 S2: shared FT8 decoder config. Station startup in `run`
        // applies the tier before the FT8 hot loop starts.
        // Seed the shared decoder config with the active protocol from
        // [rig].mode so the FT8 hot loop actually demodulates FT4 (4-GFSK / FT4
        // Costas) in FT4 mode, not just retunes the slot grid. Without this the
        // decoder would run FT8 geometry against FT4 audio. mode=FT8 →
        // protocol=Ft8, byte-identical to the previous `Ft8Config::default()`.
        //
        // decoder-speed-overhaul Task 14 / PAN-156 / PAN-164: publish the
        // initial budget and the effort preset's Ft8Config overrides
        // together, before the window is shared, assuming
        // `HardwareTier::Fast` until the tier is known — the same
        // "innocent until proven otherwise" convention `tier::initialize`
        // already uses for `scoped_fast_path`. `tier::initialize`
        // re-publishes with the real tier on both the synchronous
        // cache-hit path and the async probe-completion path, and
        // `tui_relay.rs`'s `CycleDecodeEffort` handler on every live
        // preset switch — so this seeds the starting point only.
        let mut decode_window_init = DecodeWindowConfig::new(
            Ft8Config {
                protocol: active_protocol,
                ..Ft8Config::default()
            },
            0,
        );
        effort::seed_effort_budget(
            decoder_effort_init,
            decoder_budget_override_init,
            pancetta_ft8::tier_probe::HardwareTier::Fast,
            &mut decode_window_init,
        );
        let decode_window = Arc::new(RwLock::new(decode_window_init));
        // decoder-speed-overhaul Task 15: the operator's current decode-effort
        // preset, so the TUI's `e` cycle key has a starting point that
        // matches `[decoder].effort` rather than always starting from Auto.
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            decoder_effort_init.as_u8(),
        ));
        // Assume Fast until the tier probe resolves (same convention as the
        // `decode_window` seed just above); `tier::initialize`
        // re-seeds this with the real tier on both the cache-hit and
        // background-probe-completion paths.
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));
        // Created here (not inside start_autonomous_component) so the FT8
        // pipeline — started earlier in run() — captures a live Sender by
        // value at start_ft8_pipeline time. Creating it later left the FT8
        // thread's clone permanently None (start_pipeline() runs before
        // start_autonomous_component()), so waterfall rows never reached the
        // autonomous operator's spectral_snapshot, and placement_snapshot()
        // (which requires it) always returned None — leaving the TX-placement
        // instrument that replaced the waterfall in Operate/Hunt/Run views
        // permanently blank.
        let (waterfall_to_auto_tx, waterfall_to_auto_rx) =
            crossbeam_channel::bounded::<Vec<Vec<f32>>>(2);

        // PAN-59: live rig-config-switch request channel. The TUI
        // command-relay task (`tui_relay.rs`) only holds cloned `Arc`/channel
        // handles, never `&mut ApplicationCoordinator` — Hamlib's reconnect
        // needs `&mut self`, so the request routes through here into
        // `run_main_loop`, the only place already holding `&mut self` in a
        // loop. Capacity 1: at most one reconnect is ever in flight. I4 fix
        // (PAN-59 review): the relay's `SelectRig` handler uses `try_send`
        // (never blocks) and hands the response wait off to a spawned task,
        // so it does NOT wait for a previous response before this channel
        // can accept the next request's send attempt -- a `try_send` while a
        // reconnect is still in flight simply fails `Full` and the relay
        // reports "already in progress" instead of queuing or blocking.
        let (hamlib_reconnect_tx, hamlib_reconnect_rx) =
            tokio::sync::mpsc::channel::<crate::coordinator::hamlib::HamlibReconnectRequest>(1);
        let config_watch_path = config_path.clone();

        let coordinator = Self {
            id,
            config,
            message_bus: message_bus.clone(),
            tui_failure: Arc::new(std::sync::Mutex::new(None)),
            named_task_handles: Vec::new(),
            decode_handles: None,
            restart_budget: RestartBudget::new(),
            component_status: Arc::new(RwLock::new(HashMap::new())),
            is_running: Arc::new(AtomicBool::new(false)),
            shutdown_signal,
            abort_current_tx: Arc::new(AtomicBool::new(false)),
            // Runtime intent belongs to the application lifetime, not a component restart.
            autonomous_enabled_runtime: Arc::new(AtomicBool::new(headless)),
            autonomous_config_enabled,
            tx_late_max_ms_live,
            // Default global TX policy = Full (initiate + respond, the
            // historical behavior). Operator cycles it from the TUI.
            tx_policy: Arc::new(std::sync::atomic::AtomicU8::new(
                pancetta_core::TxPolicy::default().as_u8(),
            )),
            tx_restart_inhibit: Arc::new(AtomicU32::new(0)),
            gain_sweep_options: None,
            gain_sweep_original: Arc::new(std::sync::Mutex::new(None)),
            sweep_capture: Arc::new(std::sync::Mutex::new(
                pipeline::GainCaptureRegistry::default(),
            )),
            hamlib_leaked_tx_inhibits: 0,
            hamlib_command_loop_ready: Arc::new(AtomicBool::new(true)),
            hamlib_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            overload_measurements: crossbeam_channel::bounded(4),
            overload_connection: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            overload_capture_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            receive_gain_epoch: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            hamlib_command_in_flight: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            // Default TX-frequency mode = Hold (operator's picked offset is
            // sticky; pancetta never moves it autonomously). Operator switches
            // to Auto from the TUI (`f`). PAN-270: seeded from the
            // session-resolved value so a restored Auto choice is in effect
            // from the first autonomous decision. Startup seeding is NOT a
            // transition and does not bump the generation below (PAN-39).
            tx_freq_mode: Arc::new(std::sync::atomic::AtomicU8::new(
                session_startup.tx_freq_mode.as_u8(),
            )),
            // PAN-39: bumped once per `tx_freq_mode` store (see the
            // `ToggleTxFreqMode`/`SetTxOffset` handlers in `tui_relay.rs`) so
            // the autonomous operator's `decide_at` can detect a Hold/Auto
            // transition it didn't directly observe.
            tx_freq_mode_generation: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            // 0 = no console input seen yet → not present → respond-only
            // initiation until the operator touches the keyboard.
            last_operator_input_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            service_notify: Arc::new(service_notify::ServiceNotify::new()),
            startup_time,
            audio_device,
            no_audio,
            audio_path_supervised: false,
            headless,
            plain_front_end: false,
            wav_path,
            replay_path,
            tx_drive_config_path: config_path.clone(),
            config_path,
            tx_drive,
            config_write_is_toml,
            pancetta_home_override: pancetta_home,
            // PAN-270: the coordinator-owned session record (canonical from
            // `resolve` on) and the resolved state-file path. The TUI relay
            // clones both and persists every live choice through
            // `session_state::persist_session_choice` — the single write seam.
            session_record: Arc::new(std::sync::Mutex::new(session_startup.record)),
            session_state_path,
            session_report,
            qrz_xml_base_url_override: None,
            test_tx,
            test_tx_offset,
            cached_lookup: std::sync::Arc::new(
                crate::priority_evaluator::CachedStationLookup::with_recent_failure_window(
                    recent_failure_window,
                ),
            ),
            cqdx_bridge: None,
            tui_msg_tx: None,
            waterfall_to_auto_tx: Some(waterfall_to_auto_tx),
            waterfall_to_auto_rx,
            active_qso_ap: std::sync::Arc::new(std::sync::RwLock::new(Vec::new())),
            active_qso_freq_hz: std::sync::Arc::new(std::sync::RwLock::new(None)),
            active_tx_offsets: Arc::new(std::sync::RwLock::new(HashMap::new())),
            fp_filter: std::sync::Arc::new(std::sync::RwLock::new(None)),
            cross_time_state: std::sync::Arc::new(pancetta_qso::CrossTimeState::empty()),
            decode_clock_hint: Arc::new(std::sync::Mutex::new(
                decode_clock_hint::DecodeClockHint::default(),
            )),
            cross_sequence_cache: std::sync::Arc::new(std::sync::RwLock::new(
                pancetta_qso::CrossSequenceCallCache::default(),
            )),
            tui_relay_handle: None,
            clock_skew: crate::clock_skew::ClockSkewShared::new(),
            clock_monitor_handle: None,
            // Initialize to 0 — hamlib will read the actual rig frequency on startup.
            // If hamlib isn't available, the TUI default (14.074) takes over.
            operating_frequency_hz: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            // PAN-359: empty until the cqdx bridge's first activation fetch.
            worked_references: pancetta_qso::WorkedReferenceBook::new(),
            never_call,
            // 0 = simplex; the TUI SetSplit relay writes the split TX dial when
            // the operator enables split mode on the rig.
            split_tx_frequency_hz: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            // 0 = unset / auto; the TUI 'o' modal writes the operator-held
            // TX audio offset when the operator pins a specific frequency.
            tx_offset_hold_hz: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            // Active protocol slot length, derived from [rig].mode above
            // (default 15e9 for FT8). Set once; read by the decode/DSP paths.
            active_slot_ns,
            slot_clock,
            slot_clock_events: tokio::sync::watch::channel(None).0,
            slot_clock_driver_handle: None,
            // Active digital-mode protocol from [rig].mode (default Ft8),
            // encoded for atomic storage. Written by `try_switch_operating_mode`
            // when the operator cycles mode live (Task 7).
            active_protocol_mode: Arc::new(std::sync::atomic::AtomicU8::new(
                active_operating_mode.as_u8(),
            )),
            // Decode phase the parity-stamping sites subtract (FT8 → 13e9 ns).
            active_decode_phase_ns: Arc::new(std::sync::atomic::AtomicI64::new(
                active_decode_phase_ns_init,
            )),
            decode_last_elapsed_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            decode_last_budget_exhausted: Arc::new(AtomicBool::new(false)),
            current_decode_effort,
            resolved_hardware_tier,
            display_feed_enabled: display_feed_enabled.clone(),
            display_feed: None,
            wsjtx_enabled: Arc::new(AtomicBool::new(wsjtx_enabled_init)),
            fox_mode: Arc::new(AtomicBool::new(false)),
            fox_max_streams: Arc::new(AtomicUsize::new(fox_max_streams_init)),
            ptt_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            ptt_sync_gate: Arc::new(tokio::sync::Mutex::new(())),
            qso_transition_gate: Arc::new(tokio::sync::Mutex::new(())),
            relocation_epochs: Arc::new(pancetta_qso::qso_manager::TxRelocationEpochs::default()),
            tx_requeue: tx::TxRequeue::default(),
            tx_frame_log: None,
            decode_history: None,
            #[cfg(any(test, feature = "test-harness"))]
            tx_before_ptt_gate: Arc::new(tokio::sync::Notify::new()),
            #[cfg(test)]
            key_down_probe: Arc::new(tx::KeyDownProbe::default()),
            last_ptt_on_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_ptt_off_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            pending_ptt_off: tx::PendingPttOff::default(),
            hamlib_drain_stop: Arc::new(AtomicBool::new(false)),
            // C9 dedup anchor — no pancetta-initiated frequency command yet.
            last_freq_command: Arc::new(std::sync::Mutex::new(None)),
            rigctld_process: None,
            rigctld_spawned_ptt: None,
            rigctld_start_deferred: false,
            managed_rigctld_recovery: None,
            rig_handle: None,
            ptt_line: Arc::new(ptt_line::PttLine::serial()),
            #[cfg(test)]
            test_mock_rig: None,
            #[cfg(test)]
            test_arm_clock: None,
            #[cfg(test)]
            test_ptt_line_device: None,
            #[cfg(test)]
            test_managed_rigctld_bind_wait: None,
            #[cfg(test)]
            test_managed_rigctld_after_failed_probe: None,
            rig_handle_is_real: false,
            installed_audio_keyed: None,
            // Audio opens before Hamlib starts. Its empty ring can start in
            // the configured mode, and Hamlib updates the route on install.
            vox_halt_generation: Arc::new(std::sync::atomic::AtomicU64::new(u64::from(
                vox_audio_keyed,
            ))),
            hamlib_children: None,
            hamlib_orphans: Vec::new(),
            hamlib_pending_frequency: Arc::new(std::sync::Mutex::new(HashMap::new())),
            hamlib_pending_split: Arc::new(std::sync::Mutex::new(None)),
            station_agent_poll: None,
            station_agent_live: None,
            config_reload_watcher: None,
            config_watch_path,
            config_link_dirs: Vec::new(),
            config_target_dir: None,
            config_target_file: None,
            config_file_warnings: Vec::new(),
            config_reload_rx: None,
            config_file_baseline: None,
            config_reload_loader: None,
            pending_autonomous_cq_dispatch_failures: Arc::new(std::sync::Mutex::new(Vec::new())),
            #[cfg(test)]
            qso_admission_for_test: None,
            autonomous_cq_attempts: Arc::new(std::sync::Mutex::new(
                std::collections::HashSet::new(),
            )),
            autonomous_self_cq_dispatches: Arc::new(std::sync::Mutex::new(
                std::collections::VecDeque::new(),
            )),
            pending_qso_offset_requests: Arc::new(std::sync::Mutex::new(Vec::new())),
            pending_cq_offset_nudge: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            message_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_audio_timestamp: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            last_decode_timestamp: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            audio_output_default: Arc::new(AtomicBool::new(false)),
            audio_output_alive: Arc::new(AtomicBool::new(true)),
            health_audio_alive: Arc::new(AtomicBool::new(false)),
            health_watch: Arc::new(std::sync::Mutex::new(alerts::health::HealthWatch::new())),
            audio_output_reopen_exhausted: Arc::new(AtomicBool::new(false)),
            audio_input_fallback: Arc::new(AtomicBool::new(false)),
            audio_input_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            ptt_off_unconfirmed: Arc::new(AtomicBool::new(false)),
            ptt_off_confirmations: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            degraded_summary: Arc::new(std::sync::Mutex::new(None)),
            upload_outbox: None,
            upload_outbox_task: None,
            qso_upload_statuses: qso_upload_status::UploadStatusRegistry::shared(),
            heard_by: heard_by::new_shared(),
            lotw_shared: lotw_activity::new_shared(),
            lotw_lookup: None,
            lotw_data_dir: pancetta_core::data_dir::current(),
            heard_by_refresh: Arc::new(tokio::sync::Notify::new()),
            qso_logged: qso_logged::QsoLoggedRelay::new(message_bus.clone(), display_feed_enabled),
            adif_subscribers: qso::AdifSubscribers::new(),
            upload_health: Arc::new(std::sync::Mutex::new(Default::default())),
            audio_reopen_tx: None,
            hamlib_reconnect_tx,
            hamlib_reconnect_rx: Some(hamlib_reconnect_rx),
            rig_conn_state: Arc::new(std::sync::atomic::AtomicU8::new(
                crate::coordinator::hamlib::RigConnState::default().as_u8(),
            )),
            scoped_fast_path: Arc::new(AtomicBool::new(false)),
            // Seeded above (Task 14 / PAN-164) from `[decoder]`
            // effort/budget_ms and the assumed-then-probed hardware tier;
            // re-published on tier-probe completion by `tier::initialize`.
            decode_window,
            startup_decode_budget_override: decoder_budget_override_init,
            config_warnings,
            active_tx_qsos: Arc::new(std::sync::RwLock::new(HashSet::new())),
            fox_admitted_qsos: Arc::new(std::sync::RwLock::new(HashSet::new())),
            latest_tx_intent: Arc::new(std::sync::RwLock::new(HashMap::new())),
            // Shared remote-TX arm. Fresh (unarmed, not killed), then seed
            // each channel's LOCAL operator consent from its own config. With
            // a channel's consent OFF (the default) `tx_permitted(_, channel)`
            // is always false for that channel, and with the station-agent
            // channel's consent OFF nothing can arm at all.
            remote_tx_arm: {
                let mut st = pancetta_agent::arm::ArmState::new();
                let now_ms = UtcTimestamp::now().as_millisecond();
                let _ = st.set_channel_consent(
                    pancetta_agent::arm::ConsentChannel::StationAgent,
                    station_agent_tx_consent_init,
                    now_ms,
                );
                let _ = st.set_channel_consent(
                    pancetta_agent::arm::ConsentChannel::WsjtxUdp,
                    wsjtx_allow_tx_initiation_init,
                    now_ms,
                );
                Arc::new(std::sync::Mutex::new(st))
            },
            audit_log: audit_log_init,
            wsjtx_qso_events_rx: None,
            qso_manager_for_supervisor: None,
            qso_manager_watch: tokio::sync::watch::channel(None).0,
            autonomous_operator_watch: tokio::sync::watch::channel(None).0,
            qso_consumer_ready: tokio::sync::watch::channel(false).0,
        };

        coordinator
            .cached_lookup
            .set_needed_means(coordinator.config.read().await.autonomous.needed_means);
        info!("Application Coordinator initialized with ID: {}", id);
        Ok(coordinator)
    }

    /// Start the application and all components
    pub async fn run(mut self) -> Result<()> {
        let span = span!(Level::INFO, "coordinator_run");
        let _enter = span.enter();

        info!("Starting Pancetta application");

        // Apply the cached or deferred tier before starting any components.
        // A due probe runs in the background. Keep it out of construction
        // so component-only users don't benchmark the receive pipeline.
        let effort = pancetta_config::DecodeEffort::from_u8(
            self.current_decode_effort.load(Ordering::Acquire),
        );
        self.scoped_fast_path = tier::initialize(
            effort,
            self.startup_decode_budget_override,
            self.current_decode_effort.clone(),
            self.resolved_hardware_tier.clone(),
            self.decode_window.clone(),
        )
        .await;

        self.is_running.store(true, Ordering::Release);

        // If WAV playback mode, run the short-circuit pipeline and exit
        if let Some(ref wav_path) = self.wav_path {
            let path = wav_path.clone();
            return self.run_wav_playback(path).await;
        }

        // PAN-358: publish slot-clock events (read every 250 ms) so an
        // event-driven consumer wakes on a step even when no other consumer
        // reads the clock. Unsupervised and advisory, like the clock monitor.
        // The guard stops it if `run()` returns early on a startup error.
        let slot_clock_driver = slot_clock_driver::spawn_slot_clock_driver(
            self.slot_clock(),
            self.slot_clock_events.clone(),
            self.shutdown_signal.clone(),
        );
        let _slot_clock_driver_guard =
            slot_clock_driver::AbortDriverOnDrop::new(&slot_clock_driver);
        self.slot_clock_driver_handle = Some(slot_clock_driver);

        // PAN-575: opt-in, display-only LoTW activity marker (off, replay,
        // plain and headless start nothing; the --wav short circuit above
        // already returned before this registration). Starts before the
        // pipeline so the full-screen TUI is constructed with the lookup
        // already in place.
        self.start_lotw_activity_component().await?;

        // Start all components in dependency order using point-to-point channels
        self.start_pipeline().await?;

        // Start auxiliary components.
        //
        // No rig means `operating_frequency_hz` never gets the rig-read that
        // normally seeds it (hamlib.rs, get_frequency on connect). Left at 0 it
        // corrupts every downstream consumer: remote snapshots would report
        // BAND 0MHZ (remote_gateway/mod.rs), QSO metadata would stamp near-zero
        // RF frequency (qso.rs set_dial_frequency_source), and the DB-seed band
        // lookup would pass 0 Hz into `frequency_to_band` before falling back
        // to the "20m" string literal (qso.rs, ~line 2124) — leaving the atomic
        // and that string disagreeing. Seed it to the same 20 m default the TUI
        // itself falls back to when hamlib hasn't reported yet (tui_relay.rs
        // `operating_freq_mhz` fallback of 14.074 MHz), so every consumer of
        // the shared atomic agrees on a real band from the first slot.
        //
        // This is a pure in-memory atomic store with nothing hamlib-specific
        // about it, and replay mode starts no rig at all — exactly the case
        // that needs the seed most.
        if self.replay_mode() {
            const REPLAY_DEFAULT_DIAL_HZ: u64 = 14_074_000;
            self.operating_frequency_hz
                .store(REPLAY_DEFAULT_DIAL_HZ, Ordering::Relaxed);
        }

        // `--replay` deliberately does NOT start Hamlib. The audio the
        // pipeline is decoding is a recording, not live off-air signal, but
        // every stage downstream of the decoder (QSO engine, autonomous
        // operator, TX worker) treats it as live: an operator who runs a demo
        // against an already-configured rig (`[rig.interface] enabled = true`)
        // would otherwise have the real transmitter keyed in response to
        // historical traffic. Skipping Hamlib startup removes the PTT
        // capability outright rather than relying on a downstream gate. The
        // TX path tolerates the missing Hamlib route (PTT-on is dropped).
        if self.replay_mode() {
            info!("Replay mode: skipping Hamlib startup, no real transmitter control");
        } else {
            self.start_hamlib_component().await?;
        }
        self.start_qso_component().await?;

        // Initialize cqdx.io integration (before autonomous, so rarity/needed data is available)
        self.start_cqdx_component().await;

        // hb-062 + Phase-5 hardening #1: build production FP filter.
        // Sources:
        //   1. ~/.pancetta/qsos.adi (operator log)
        //   2. ~/.pancetta/callsign_seed.txt (operator-curated seed list)
        //   3. cqdx-spotted callsigns (refreshed periodically from cqdx_bridge)
        //   4. rolling window populated by accepted decodes this session
        // Cold-start lenient: accept all decodes until reference size
        // reaches `COLD_START_THRESHOLD` (5). The 2026-05-30 live capture
        // showed the previous threshold of 100 left the filter dormant
        // the entire session — empty ADIF + no cqdx config meant
        // reference_size stayed at 0 for 149 minutes and ~3.4k
        // OSD-fabricated decodes leaked through. A small seed file is
        // now enough to flip into strict mode immediately.
        const COLD_START_THRESHOLD: usize = 5;
        {
            // PAN-376: the worked-call history lives in the data directory
            // (and honours the test-only home override).
            let fp_data_dir = data_dir_for(self.pancetta_home_override.as_deref());
            let adif_path = fp_data_dir.as_ref().map(|d| d.join("qsos.adi"));
            let seed_path = fp_data_dir.as_ref().map(|d| d.join("callsign_seed.txt"));
            let adif_count = adif_path
                .as_ref()
                .filter(|p| p.exists())
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|t| pancetta_qso::callsign_continuity::parse_adif_calls(&t).len())
                .unwrap_or(0);
            let seed: Vec<String> = seed_path
                .as_ref()
                .and_then(|p| {
                    pancetta_qso::callsign_continuity::parse_seed_file(p)
                        .map_err(|e| {
                            warn!("FP filter: failed to read seed file {:?}: {}", p, e);
                            e
                        })
                        .ok()
                })
                .unwrap_or_default();
            let seed_count = seed.len();
            let initial_cqdx_spotted: std::collections::HashSet<String> =
                if let Some(ref bridge) = self.cqdx_bridge {
                    let cache = bridge.cache();
                    let guard = cache.read().await;
                    guard.spotted_callsigns()
                } else {
                    std::collections::HashSet::new()
                };
            let cqdx_count = initial_cqdx_spotted.len();
            match pancetta_qso::callsign_continuity::build_filter_with_seed(
                adif_path.as_deref(),
                initial_cqdx_spotted,
                seed,
                500, // rolling-window capacity
                COLD_START_THRESHOLD,
            ) {
                Ok(filter) => {
                    let total_unique = filter.reference_size();
                    info!(
                        target: "pancetta::fp_filter",
                        "FP filter sources: adif={} cqdx={} seed={} total_unique={} cold_start_threshold={}",
                        adif_count, cqdx_count, seed_count, total_unique, COLD_START_THRESHOLD
                    );
                    if total_unique < COLD_START_THRESHOLD {
                        warn!(
                            target: "pancetta::fp_filter",
                            "FP filter reference set is small ({}/{}); decodes will pass unfiltered \
                             until rolling window populates. Populate {} or configure cqdx for \
                             better coverage.",
                            total_unique,
                            COLD_START_THRESHOLD,
                            seed_path
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "~/.pancetta/callsign_seed.txt".to_string())
                        );
                    }
                    // PAN-290: this write replaces the whole value, so a
                    // poison flag left by an earlier panic no longer
                    // describes the data: recover the guard and clear it.
                    *self
                        .fp_filter
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) =
                        Some(std::sync::Arc::new(filter));
                    self.fp_filter.clear_poison();
                }
                Err(e) => {
                    warn!("FP filter init failed, decodes will pass unfiltered: {}", e);
                }
            }
        }

        // PAN-347: the operator's home entity, from `[station] callsign`,
        // is never needed or ATNO. While no cqdx list has loaded, the local
        // logbook (seeded by the QSO task) answers needed and ATNO; with
        // neither, the scorer guesses "needed unless the home entity".
        {
            let operator_callsign = self.config.read().await.station.callsign.clone();
            let home = pancetta_core::dxcc::entity_for_callsign(&operator_callsign);
            self.cached_lookup.set_home_entity(home);
            info!(
                target: "priority",
                "needed fallback: home entity {} (from {}); the local logbook answers \
                 needed and ATNO when selected by the local needed policy {:?}",
                home.unwrap_or("unknown"),
                operator_callsign,
                self.config.read().await.autonomous.needed_means
            );
        }

        self.start_transmitter_component().await?;

        // If --test-tx was passed, inject a single TransmitRequest after a
        // brief settle period, then trigger shutdown after a generous window
        // covering the worst-case TX cycle (slot wait + 12.64s TX + tail).
        if let Some(test_tx_text) = self.test_tx.clone() {
            let bus = self.message_bus.clone();
            let shutdown = self.shutdown_signal.clone();
            let offset = self.test_tx_offset;
            tokio::spawn(async move {
                // Settle: let hamlib spawn rigctld and connect.
                tokio::time::sleep(Duration::from_secs(3)).await;

                info!(
                    "TEST-TX: injecting TransmitRequest '{}' at offset {:.0} Hz",
                    test_tx_text, offset
                );

                let req = crate::message_bus::ComponentMessage::new(
                    crate::message_bus::ComponentId::Coordinator,
                    crate::message_bus::ComponentId::Ft8Transmitter,
                    crate::message_bus::MessageType::TransmitRequest {
                        attempt_id: None,
                        message_text: test_tx_text.clone(),
                        frequency_offset: offset,
                        qso_id: None,
                        tx_parity: None, // test-TX injection: no DX context
                        origin: crate::message_bus::TxOrigin::Local,
                        remote_client_key_id: None,
                    },
                    Instant::now(),
                );
                if let Err(e) = bus.send_message(req).await {
                    error!("TEST-TX: send TransmitRequest failed: {}", e);
                    shutdown.store(true, Ordering::Release);
                    return;
                }

                // Worst case: ≤16s slot wait + 12.64s TX + tail/settle = ~30s.
                tokio::time::sleep(Duration::from_secs(35)).await;
                info!("TEST-TX: cycle window elapsed — shutting down");
                shutdown.store(true, Ordering::Release);
            });
        }

        self.start_autonomous_component().await?;
        self.start_dx_cluster_component().await?;
        // Under `--replay` this starts the component in its uploads-disabled
        // (noop drain) form -- see `start_pskreporter_component`.
        self.start_pskreporter_component().await?;
        // PAN-569: opt-in, display-only heard-by query (off, replay and
        // N0CALL start nothing).
        self.start_heard_by_component().await?;
        self.start_display_feed().await?;
        self.start_remote_gateway_component().await?;
        self.start_station_agent_component().await?;
        self.start_wsjtx_udp_component().await?;
        // PAN-381: the receive-only WSJT-X decode listener (display only).
        self.start_wsjtx_decode_ingest().await?;

        // Start coordinator tasks
        self.start_coordinator_tasks().await?;

        // PAN-114: in-session clock-skew monitor (one SNTP query to
        // pool.ntp.org 30 s after start, then every 30 min). Never under
        // `--replay`: no SNTP query leaves a replay. (`--wav` returned above.)
        if !self.replay_mode() {
            use crate::clock_skew::{sntp_clock_offset, NTP_SERVER, SNTP_TIMEOUT};
            self.clock_monitor_handle = Some(clock_monitor::spawn_clock_skew_monitor(
                self.message_bus.clone(),
                self.clock_skew.clone(),
                self.shutdown_signal.clone(),
                clock_monitor::ClockMonitorSchedule::default(),
                Arc::new(|| sntp_clock_offset(NTP_SERVER, SNTP_TIMEOUT).map_err(|e| e.to_string())),
                self.slot_clock(),
            ));
        }

        let startup_duration = self.startup_time.elapsed();
        info!(
            "Application startup completed in {:.2}s",
            startup_duration.as_secs_f64()
        );

        // Main application loop
        let sweep_handle = match self.start_gain_sweep().await {
            Ok(handle) => handle,
            Err(error) => {
                self.shutdown().await?;
                return Err(error);
            }
        };
        if !self.replay_mode() {
            self.service_notify.startup.store(true, Ordering::Release);
        }
        let main_loop_result = self.run_main_loop().await;
        // The clock-skew monitor is advisory and holds no resources; stop it
        // before the component teardown (or an early error return) rather
        // than waiting out its tick.
        if let Some(handle) = self.clock_monitor_handle.take() {
            handle.abort();
        }
        if let Some(handle) = self.slot_clock_driver_handle.take() {
            handle.abort();
        }
        // Cleanup runs even if either the main loop or experiment failed.

        // Graceful shutdown
        let sweep_result = self.shutdown_with_gain_sweep(sweep_handle).await;
        main_loop_result?;
        sweep_result?;

        Ok(())
    }

    /// `true` when this process was started with `--replay` (see
    /// `replay_path`): the audio being decoded is a historical off-air
    /// recording, not live signal.
    ///
    /// **This is the single predicate every "does this run touch the outside
    /// world — or the operator's real log?" gate must consult.** Everything
    /// downstream of the decoder treats replayed decodes as live traffic and
    /// re-stamps them with the current wall clock, so any component that keys
    /// a transmitter, publishes reception data off-box, or persists a contact
    /// has to short-circuit here or it will emit fabricated live data. Current
    /// consumers:
    ///
    /// - Hamlib startup (`run`) — skipped outright, so no PTT capability.
    /// - PSKReporter (`psk_reporter.rs`) — forced onto its uploads-disabled
    ///   (noop-drain) path.
    /// - cqdx.io spot reporting (`autonomous.rs`) — `report_spots` suppressed.
    /// - WSJT-X UDP companion protocol (`wsjtx_udp/mod.rs`) — forced onto its
    ///   drain-only path, so no Decode/Status datagrams reach GridTracker,
    ///   JTAlert, or any other logging companion on the LAN.
    /// - Per-QSO logbook uploads (`qso.rs`) — ClubLog/QRZ/LoTW/eQSL/cqdx.io
    ///   subscriber never spawned, so a QSO "completed" off replayed traffic
    ///   can't be filed as a real contact.
    /// - Local ADIF source of truth (`qso.rs`, `start_local_qso_log_writers`)
    ///   — the `~/.pancetta/qsos.adi` appender is not opened and its
    ///   `QsoCompleted` subscriber is not spawned. This one is not an outbound
    ///   integration, but the ADIF file is what every outbound integration is
    ///   eventually fed from (manual upload, TQSL, another logger's import),
    ///   and ADIF has no standard "not a real contact" field to tag a replayed
    ///   record with — only `APP_<PROGRAMID>_*`, which no other tool honours.
    ///   So it is dropped, not tagged.
    /// - Local SQLite QSO index (`qso.rs`, `start_local_qso_log_writers`) —
    ///   the `~/.pancetta/qso.db` logger is not constructed, so a replayed
    ///   contact never lands in the index either (nor in the duplicate/worked
    ///   history rebuilt from it on the next run). The startup
    ///   duplicate-history seed further down still *reads* the ADIF/index (and
    ///   rebuilds the index from the ADIF when it is stale) — that is a read
    ///   of pre-existing contacts, and never a write of a replayed one.
    /// - Remote-view gateway (`remote_gateway/mod.rs`) — `start_display_feed`
    ///   ANDs this gate over its WHOLE `wants_feed` disjunction, so neither
    ///   consumer (localhost gateway, station agent) can start the pump, and
    ///   `start_remote_gateway_component` refuses to bind its WebSocket
    ///   listener, so no connected client (loopback or otherwise) is ever
    ///   streamed replayed decodes.
    /// - Station agent (`station_agent/mod.rs`) — `start_station_agent_component`
    ///   takes its disabled/unpaired drain-only path before loading keys or
    ///   dialing the relay, so replayed decodes are never broadcast to relay
    ///   peers AND no remote peer can send control frames (QSY/QSO actions)
    ///   into a demo process.
    /// - Clock-skew monitor (`coordinator/clock_monitor.rs`) — not started, so
    ///   no SNTP query leaves a replay.
    /// - Local TX log (`tx.rs`, `ensure_tx_frame_log`) — `~/.pancetta/tx-log.jsonl`
    ///   is not opened. Replay starts no Hamlib, so no frame is really
    ///   transmitted.
    /// - Decode history (`decode_history.rs`, `ensure_decode_history`) —
    ///   `<data-dir>/history/*-ALL.TXT` is not opened and retention does not
    ///   run, so a replayed decode is never written as today's traffic and no
    ///   live history file is deleted.
    /// - WAV recording (`dsp.rs`'s `resolve_wav_recording`, which also gates
    ///   `audio.rs`'s raw 48 kHz diagnostic capture) — never enabled, even
    ///   with `[audio.recording] auto_record = true`, so a replayed window
    ///   is never written back out as a fresh capture stamped with today's
    ///   date and a `_20m` band (GH #265).
    ///
    /// Add new outbound integrations — and any new persistence of a
    /// "completed" contact — to that list rather than inventing a second
    /// replay check.
    pub(crate) fn replay_mode(&self) -> bool {
        self.replay_path.is_some()
    }

    /// Shared split-TX dial atomic (0 = simplex). Written by the TUI SetSplit
    /// relay, read by the QSO RF stamp.
    /// PAN-251: the atomics a station-wide halt stores (Shift+Q and the
    /// SWR trip share `tx_halt::TxHaltHandles::halt`).
    pub(crate) fn tx_halt_handles(&self) -> tx_halt::TxHaltHandles {
        tx_halt::TxHaltHandles {
            abort_current_tx: self.abort_current_tx.clone(),
            autonomous_enabled: self.autonomous_enabled_runtime.clone(),
            tx_policy: self.tx_policy.clone(),
            vox_halt_generation: self.vox_halt_generation.clone(),
        }
    }

    pub(crate) fn split_tx_frequency_hz(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.split_tx_frequency_hz.clone()
    }

    /// Operator-held manual TX audio offset atomic in Hz (0 = unset / auto).
    /// Written by the TUI 'o' set-offset modal; read by the manual-call handler
    /// in [`start_qso_component`] to place our TX at a held offset instead of
    /// defaulting to the DX's audio frequency.
    pub(crate) fn tx_offset_hold_hz(&self) -> Arc<std::sync::atomic::AtomicU64> {
        self.tx_offset_hold_hz.clone()
    }

    /// Active protocol slot-length atomic in nanoseconds (FT8 → 15e9, FT4 →
    /// 7.5e9), derived once at startup from `[rig].mode`. Cloned into the
    /// decode loop's parity-stamping sites (`SlotParity::of_with_period`).
    pub(crate) fn active_slot_ns(&self) -> Arc<std::sync::atomic::AtomicI64> {
        self.active_slot_ns.clone()
    }

    /// PAN-358: the coordinator's one UTC slot clock (a shared handle).
    pub(crate) fn slot_clock(&self) -> pancetta_core::SlotClock {
        self.slot_clock.clone()
    }

    /// PAN-358: a receiver for the slot-clock driver's published events.
    pub(crate) fn slot_clock_events(
        &self,
    ) -> tokio::sync::watch::Receiver<Option<pancetta_core::slot_clock::ClockEvent>> {
        self.slot_clock_events.subscribe()
    }

    /// Active protocol's decode-phase atomic in nanoseconds (FT8 → 13e9,
    /// FT4 → 6.5e9). Cloned into the decode loop's parity-stamping sites and
    /// (from this task onward) written by `try_switch_operating_mode`.
    pub(crate) fn active_decode_phase_ns(&self) -> Arc<std::sync::atomic::AtomicI64> {
        self.active_decode_phase_ns.clone()
    }

    /// Operator-facing decode-effort preset atomic (decoder-speed-overhaul
    /// Task 15). See the field doc comment on `current_decode_effort`.
    pub(crate) fn current_decode_effort(&self) -> Arc<std::sync::atomic::AtomicU8> {
        self.current_decode_effort.clone()
    }

    /// Best-known hardware tier atomic (decoder-speed-overhaul Task 15).
    /// See the field doc comment on `resolved_hardware_tier`.
    pub(crate) fn resolved_hardware_tier(&self) -> Arc<std::sync::atomic::AtomicU8> {
        self.resolved_hardware_tier.clone()
    }

    /// Shared remote-TX arm gate (shared handle). Cloned into the TX worker,
    /// which checks `tx_permitted(now_ms, channel)` for the request's
    /// originating channel before keying PTT for any `TxOrigin::Remote`
    /// request and drops it (fail-closed) if not permitted.
    /// In P0–P2 nothing arms it and no remote request is constructed, so it is
    /// inert; local TX never consults it.
    pub(crate) fn remote_tx_arm(&self) -> Arc<std::sync::Mutex<pancetta_agent::arm::ArmState>> {
        self.remote_tx_arm.clone()
    }

    /// The shared station-agent audit log (see the field doc comment).
    pub(crate) fn audit_log(&self) -> pancetta_agent::audit::AuditLog {
        self.audit_log.clone()
    }

    /// Raw atomic handle for hot loops (DSP thread, decode loop, TX worker)
    /// that need to poll the live mode every iteration without a function-call
    /// indirection through `Protocol`.
    pub(crate) fn active_protocol_mode(&self) -> Arc<std::sync::atomic::AtomicU8> {
        self.active_protocol_mode.clone()
    }

    /// Active digital-mode protocol (FT8 / FT4 / FT2), read live from
    /// `active_protocol_mode`. `Ft8` (the default) is byte-identical to the
    /// old write-once field's value until the first runtime switch.
    pub(crate) fn active_protocol(&self) -> pancetta_ft8::Protocol {
        protocol_from_mode(pancetta_config::OperatingMode::from_u8(
            self.active_protocol_mode
                .load(std::sync::atomic::Ordering::Relaxed),
        ))
    }

    /// Fox-mode activation flag. `false` by default (normal Hound / station
    /// operation). Toggled by [`QsoMessage::SetFoxMode`]; the QSO component
    /// reads it to switch to Fox-mode QSO sequencing and raise the answer cap.
    pub(crate) fn fox_mode(&self) -> Arc<AtomicBool> {
        self.fox_mode.clone()
    }

    /// Maximum simultaneous caller-answer QSOs while Fox mode is engaged.
    /// Seeded from `config.fox.max_streams` at construction. Shared into the
    /// QSO component task so the `maybe_answer_caller` cap can switch without
    /// re-reading config.
    pub(crate) fn fox_max_streams(&self) -> Arc<AtomicUsize> {
        self.fox_max_streams.clone()
    }
}

#[cfg(test)]
mod pan209_split_forward_tests {
    use super::forward_split_change;
    use crate::message_bus::{
        ComponentId, ComponentMessage, MessageBus, MessageType, RigControlMessage,
    };
    use crossbeam_channel::Receiver;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    /// Fill Hamlib's single slot so the next send to it is dropped.
    async fn backlog(bus: &MessageBus) -> bool {
        bus.send_message_checked(ComponentMessage::new(
            ComponentId::Hamlib,
            ComponentId::Hamlib,
            MessageType::AudioData(Vec::new()),
            Instant::now(),
        ))
        .await
        .unwrap()
    }

    fn set_splits(rx: &Receiver<ComponentMessage>) -> Vec<(bool, u64)> {
        rx.try_iter()
            .filter_map(|m| match m.message_type {
                MessageType::RigControl(RigControlMessage::SetSplit {
                    enabled,
                    tx_frequency,
                }) => Some((enabled, tx_frequency)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn delivered_split_change_is_recorded() {
        let bus = MessageBus::new(1).unwrap();
        let (_s, rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        let split = AtomicU64::new(0);
        let store = forward_split_change(&bus, ComponentId::Tui, &split, true, 15_000_000).await;
        assert_eq!(store, 15_000_000);
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
        assert_eq!(set_splits(&rx), vec![(true, 15_000_000)]);
    }

    /// The ticket's case: clearing an out-of-band split that never reaches
    /// Hamlib must leave the gate on that split.
    #[tokio::test(flavor = "current_thread")]
    async fn dropped_split_clear_keeps_the_old_split() {
        let bus = MessageBus::new(1).unwrap();
        let (_s, rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        assert!(backlog(&bus).await);
        let split = AtomicU64::new(15_000_000);
        let store = forward_split_change(&bus, ComponentId::StationAgent, &split, false, 0).await;
        assert_eq!(
            store, 15_000_000,
            "the echo carries the split still enforced"
        );
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
        assert!(set_splits(&rx).is_empty(), "no SetSplit was enqueued");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dropped_split_enable_keeps_simplex() {
        let bus = MessageBus::new(1).unwrap();
        let (_s, rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        assert!(backlog(&bus).await);
        let split = AtomicU64::new(0);
        let store = forward_split_change(&bus, ComponentId::Tui, &split, true, 15_000_000).await;
        assert_eq!(store, 0);
        assert_eq!(split.load(Ordering::Relaxed), 0);
        assert!(set_splits(&rx).is_empty());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn split_change_without_a_hamlib_channel_is_not_recorded() {
        let bus = MessageBus::new(1).unwrap();
        let split = AtomicU64::new(15_000_000);
        let store = forward_split_change(&bus, ComponentId::Autonomous, &split, false, 0).await;
        assert_eq!(store, 15_000_000);
        assert_eq!(split.load(Ordering::Relaxed), 15_000_000);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn split_change_recorded_once_hamlib_frees_room() {
        let bus = MessageBus::new(1).unwrap();
        let (_s, rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
        assert!(backlog(&bus).await);
        let rx2 = rx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = rx2.try_recv();
        });
        let split = AtomicU64::new(15_000_000);
        let store = forward_split_change(&bus, ComponentId::Tui, &split, false, 0).await;
        assert_eq!(store, 0, "delivered inside the retry window");
        assert_eq!(split.load(Ordering::Relaxed), 0);
        assert_eq!(set_splits(&rx), vec![(false, 0)]);
    }
}

#[cfg(test)]
mod tx_active_set_tests {
    use super::{active_tx_qso_key, tx_qso_is_live};
    use std::collections::HashSet;

    /// Keys are normalized (trimmed + uppercased) so producer/consumer agree.
    #[test]
    fn key_normalizes_case_and_whitespace() {
        assert_eq!(active_tx_qso_key("abc-123"), "ABC-123");
        assert_eq!(active_tx_qso_key("  AbC-123 "), "ABC-123");
    }

    /// A request with no qso_id (manual free-text / tune / test-TX) is never
    /// gated — always live.
    #[test]
    fn no_qso_id_is_always_live() {
        let empty = HashSet::new();
        assert!(tx_qso_is_live(None, &empty));
    }

    /// A request whose QSO is in the active set is allowed; one whose QSO is
    /// absent (superseded / cancelled / completed-past-grace) is dropped.
    #[test]
    fn membership_decides_live_vs_drop() {
        let mut active = HashSet::new();
        active.insert(active_tx_qso_key("qso-live"));

        // Live QSO → transmit (case-insensitive match).
        assert!(tx_qso_is_live(Some("qso-live"), &active));
        assert!(tx_qso_is_live(Some("QSO-LIVE"), &active));

        // Ended QSO not in the set → drop.
        assert!(!tx_qso_is_live(Some("qso-ended"), &active));
    }

    /// Simulate the superseded/cancelled case: the QSO id is removed from the
    /// set (as the QSO component does on terminal-Failed), and its queued TX
    /// is then dropped at key-time.
    #[test]
    fn superseded_qso_removed_then_dropped() {
        let mut active = HashSet::new();
        let a = active_tx_qso_key("qso-a");
        let b = active_tx_qso_key("qso-b");
        active.insert(a.clone());
        active.insert(b.clone());

        // qso-a is superseded → removed immediately.
        active.remove(&a);

        // qso-a's still-queued frame is now dropped; qso-b keeps transmitting.
        assert!(!tx_qso_is_live(Some("qso-a"), &active));
        assert!(tx_qso_is_live(Some("qso-b"), &active));
    }

    /// Completion grace: while the id is still present (within the ~16s grace),
    /// the final 73 is allowed; after the grace removes it, leftover backlog is
    /// dropped.
    #[test]
    fn completed_qso_grace_then_drop() {
        let mut active = HashSet::new();
        let c = active_tx_qso_key("qso-c");
        active.insert(c.clone());

        // During grace: final 73 still goes out.
        assert!(tx_qso_is_live(Some("qso-c"), &active));

        // Grace elapsed (delayed task removed it): backlog dropped.
        active.remove(&c);
        assert!(!tx_qso_is_live(Some("qso-c"), &active));
    }
}

#[cfg(test)]
mod pivot_duplicate_tests {
    use super::{active_tx_qso_key, is_pivot_duplicate};
    use std::collections::HashMap;

    /// A subsequent request for the same qso_id + identical text and
    /// frequency as an already-recorded pivot is recognized as the stale
    /// duplicate that caused the double-PTT bug.
    #[test]
    fn identical_text_after_pivot_is_duplicate() {
        let mut pivoted_once: HashMap<String, (String, f64)> = HashMap::new();
        pivoted_once.insert(
            active_tx_qso_key("qso-a"),
            ("KF9UG K5ARH 73".to_string(), 693.0),
        );

        assert!(is_pivot_duplicate(
            Some("qso-a"),
            "KF9UG K5ARH 73",
            693.0,
            &pivoted_once
        ));
        // Case/whitespace-insensitive key match, matching active_tx_qso_key.
        assert!(is_pivot_duplicate(
            Some("QSO-a "),
            "KF9UG K5ARH 73",
            693.0,
            &pivoted_once
        ));
    }

    /// PAN-73 round 6 (Codex): a same-QSO, same-text request at a DIFFERENT
    /// frequency (a stuck-DX collision-avoidance hop) is NOT a duplicate —
    /// frequency is part of the tombstone identity, same as
    /// `classify_incoming_during_tx`'s own frequency-aware duplicate check.
    #[test]
    fn same_text_different_frequency_is_not_duplicate() {
        let mut pivoted_once: HashMap<String, (String, f64)> = HashMap::new();
        pivoted_once.insert(
            active_tx_qso_key("qso-a"),
            ("KF9UG K5ARH 73".to_string(), 693.0),
        );

        assert!(
            !is_pivot_duplicate(Some("qso-a"), "KF9UG K5ARH 73", 993.0, &pivoted_once),
            "a hopped frequency must not be swallowed as the stale tombstone"
        );
    }

    /// A genuinely fresh keep-call re-send is NOT flagged as a duplicate:
    /// a different qso_id, or the same qso_id once its tombstone has been
    /// cleared (e.g. by the Step-4b stale-QSO drop path), must still
    /// transmit normally.
    #[test]
    fn fresh_resend_not_flagged_duplicate() {
        let mut pivoted_once: HashMap<String, (String, f64)> = HashMap::new();
        pivoted_once.insert(
            active_tx_qso_key("qso-a"),
            ("KF9UG K5ARH 73".to_string(), 693.0),
        );

        // Different qso_id, same text: not a duplicate.
        assert!(!is_pivot_duplicate(
            Some("qso-b"),
            "KF9UG K5ARH 73",
            693.0,
            &pivoted_once
        ));

        // Same qso_id, different text (a real ladder advance / different
        // rung): not a duplicate.
        assert!(!is_pivot_duplicate(
            Some("qso-a"),
            "KF9UG K5ARH RR73",
            693.0,
            &pivoted_once
        ));

        // Tombstone cleared (as the drop-gate does after firing, or the
        // Step-4b stale-QSO drop does on QSO end) → a later legitimate
        // re-send of the same text is no longer suppressed.
        let mut cleared = pivoted_once.clone();
        cleared.remove(&active_tx_qso_key("qso-a"));
        assert!(!is_pivot_duplicate(
            Some("qso-a"),
            "KF9UG K5ARH 73",
            693.0,
            &cleared
        ));
    }

    /// Manual / tune / test-TX (qso_id == None) is never pivoted, so it can
    /// never be flagged as a pivot duplicate either.
    #[test]
    fn no_qso_id_never_duplicate() {
        let mut pivoted_once: HashMap<String, (String, f64)> = HashMap::new();
        pivoted_once.insert(
            active_tx_qso_key("qso-a"),
            ("CQ K5ARH EM10".to_string(), 700.0),
        );
        assert!(!is_pivot_duplicate(
            None,
            "CQ K5ARH EM10",
            700.0,
            &pivoted_once
        ));
    }

    /// No prior pivot recorded for this qso_id → not a duplicate.
    #[test]
    fn no_prior_pivot_not_duplicate() {
        let pivoted_once: HashMap<String, (String, f64)> = HashMap::new();
        assert!(!is_pivot_duplicate(
            Some("qso-a"),
            "KF9UG K5ARH 73",
            693.0,
            &pivoted_once
        ));
    }

    /// Bundle-arm "Step 0-dup (bundle)" gate: the multi-TX arm applies
    /// `is_pivot_duplicate` per item in a bundle (see `tx.rs`'s
    /// `MessageType::MultiTransmitRequest` arm) rather than to a single
    /// request. Simulates that per-item filter directly: a `pivoted_once`
    /// map pre-populated from a prior bundle-arm pivot (SM2LIY's key ->
    /// its already-sent "73" text and frequency), and a subsequent bundle
    /// containing an item with that exact (qso_id, text, frequency)
    /// alongside an unrelated item — the filter must drop only the
    /// duplicate and keep the other item.
    #[test]
    fn bundle_filter_drops_only_the_matching_duplicate_item() {
        let mut pivoted_once: HashMap<String, (String, f64)> = HashMap::new();
        pivoted_once.insert(
            active_tx_qso_key("sm2liy-qso"),
            ("SM2LIY K5ARH 73".to_string(), 693.0),
        );

        // (qso_id, message_text, frequency_offset) triples standing in for
        // a bundle's items.
        let bundle: Vec<(Option<&str>, &str, f64)> = vec![
            (Some("sm2liy-qso"), "SM2LIY K5ARH 73", 693.0),
            (Some("c6avd-qso"), "C6AVD K5ARH EM10", 1728.0),
        ];

        let kept: Vec<_> = bundle
            .into_iter()
            .filter(|(qso_id, text, freq)| !is_pivot_duplicate(*qso_id, text, *freq, &pivoted_once))
            .collect();

        assert_eq!(kept, vec![(Some("c6avd-qso"), "C6AVD K5ARH EM10", 1728.0)]);
    }
}

#[cfg(test)]
mod pivot_bundle_tests {
    use super::{active_tx_qso_key, pivot_bundle_items, settle_tx_intent, LatestTxIntent};
    use crate::message_bus::TransmitRequestItem;
    use std::collections::HashMap;

    fn item(qso_id: Option<&str>, text: &str, freq: f64) -> TransmitRequestItem {
        TransmitRequestItem {
            attempt_id: None,
            message_text: text.to_string(),
            frequency_offset: freq,
            qso_id: qso_id.map(|s| s.to_string()),
            origin: crate::message_bus::TxOrigin::Local,
            remote_client_key_id: None,
        }
    }

    fn bound(mut it: TransmitRequestItem, key: Option<&str>) -> TransmitRequestItem {
        it.origin = crate::message_bus::TxOrigin::Remote;
        it.remote_client_key_id = key.map(str::to_string);
        it
    }

    fn intent(text: &str, freq: f64) -> LatestTxIntent {
        LatestTxIntent {
            attempt_id: None,
            message_text: text.to_string(),
            frequency_offset: freq,
            tx_parity: None,
            origin: crate::message_bus::TxOrigin::Local,
            remote_client_key_id: None,
            request_queued: true,
        }
    }

    fn published(text: &str) -> LatestTxIntent {
        LatestTxIntent {
            request_queued: false,
            ..intent(text, 1500.0)
        }
    }

    /// PAN-185: a checked enqueue makes the published intent pivotable.
    #[test]
    fn settle_marks_the_published_intent_queued() {
        let key = active_tx_qso_key("qso-a");
        let map = std::sync::RwLock::new(HashMap::new());
        let p = published("K1ABC N0CALL R-07");
        map.write().unwrap().insert(key.clone(), p.clone());
        settle_tx_intent(&map, &key, &p, true);
        assert_eq!(
            map.read().unwrap().get(&key),
            Some(&LatestTxIntent {
                request_queued: true,
                ..p
            })
        );
    }

    /// PAN-185: a dropped request's intent is withdrawn, never left for a
    /// pivot to target.
    #[test]
    fn settle_withdraws_the_published_intent_on_a_drop() {
        let key = active_tx_qso_key("qso-a");
        let map = std::sync::RwLock::new(HashMap::new());
        let p = published("K1ABC N0CALL R-07");
        map.write().unwrap().insert(key.clone(), p.clone());
        settle_tx_intent(&map, &key, &p, false);
        assert!(map.read().unwrap().get(&key).is_none());
    }

    /// PAN-185: a newer `MessageToSend` replaced the entry between publish
    /// and settle; settling the older one leaves the newer one alone.
    #[test]
    fn settle_leaves_a_newer_intent_untouched() {
        let key = active_tx_qso_key("qso-a");
        let map = std::sync::RwLock::new(HashMap::new());
        let older = published("K1ABC N0CALL R-07");
        let newer = published("K1ABC N0CALL RR73");
        map.write().unwrap().insert(key.clone(), newer.clone());
        settle_tx_intent(&map, &key, &older, true);
        assert_eq!(map.read().unwrap().get(&key), Some(&newer));
        settle_tx_intent(&map, &key, &older, false);
        assert_eq!(map.read().unwrap().get(&key), Some(&newer));
    }

    /// An item whose recorded intent differs from its current text gets both
    /// `message_text` and `frequency_offset` swapped, and is reported as a
    /// pivot.
    #[test]
    fn differing_intent_pivots_text_and_freq() {
        let mut latest = HashMap::new();
        latest.insert(active_tx_qso_key("qso-a"), intent("SM2LIY K5ARH 73", 693.0));
        let items = vec![item(Some("qso-a"), "SM2LIY K5ARH R-14", 690.0)];

        let (pivoted, pivots) = pivot_bundle_items(items, &latest);

        assert_eq!(pivoted[0].message_text, "SM2LIY K5ARH 73");
        assert_eq!(pivoted[0].frequency_offset, 693.0);
        assert_eq!(
            pivots,
            vec![(
                active_tx_qso_key("qso-a"),
                "SM2LIY K5ARH 73".to_string(),
                693.0
            )]
        );
    }

    /// An item with `qso_id: None` (manual / tune / test-TX) is never
    /// touched, even if a matching-key intent entry happens to exist
    /// (shouldn't occur in practice, but defensive).
    #[test]
    fn no_qso_id_never_touched() {
        let mut latest = HashMap::new();
        latest.insert(active_tx_qso_key("qso-a"), intent("CQ K5ARH EM10", 700.0));
        let items = vec![item(None, "CQ K5ARH EM10 ORIGINAL", 690.0)];

        let (pivoted, pivots) = pivot_bundle_items(items, &latest);

        assert_eq!(pivoted[0].message_text, "CQ K5ARH EM10 ORIGINAL");
        assert_eq!(pivoted[0].frequency_offset, 690.0);
        assert!(pivots.is_empty());
    }

    /// An item whose intent text MATCHES its current text is not pivoted
    /// (not a genuine advance) and is not reported as a pivot.
    #[test]
    fn matching_intent_text_is_not_a_pivot() {
        let mut latest = HashMap::new();
        latest.insert(
            active_tx_qso_key("qso-a"),
            intent("C6AVD K5ARH EM10", 1728.0),
        );
        let items = vec![item(Some("qso-a"), "C6AVD K5ARH EM10", 1728.0)];

        let (pivoted, pivots) = pivot_bundle_items(items, &latest);

        assert_eq!(pivoted[0].message_text, "C6AVD K5ARH EM10");
        assert_eq!(pivoted[0].frequency_offset, 1728.0);
        assert!(pivots.is_empty());
    }

    /// PAN-72 (Codex round 5 on PR #350, finding 1): a bundled item whose
    /// intent carries the SAME text at a DIFFERENT offset is still a genuine
    /// advance — an adaptive TX-offset switch relocates the QSO without
    /// re-rendering the frame — and must pivot onto the fresher offset rather
    /// than key on the one the switch existed to leave.
    #[test]
    fn matching_text_at_a_fresher_offset_is_a_pivot() {
        let mut latest = HashMap::new();
        latest.insert(
            active_tx_qso_key("qso-a"),
            intent("C6AVD K5ARH EM10", 2128.0),
        );
        let items = vec![item(Some("qso-a"), "C6AVD K5ARH EM10", 1728.0)];

        let (pivoted, pivots) = pivot_bundle_items(items, &latest);

        assert_eq!(pivoted[0].message_text, "C6AVD K5ARH EM10");
        assert_eq!(pivoted[0].frequency_offset, 2128.0);
        assert_eq!(
            pivots,
            vec![(
                active_tx_qso_key("qso-a"),
                "C6AVD K5ARH EM10".to_string(),
                2128.0
            )]
        );
    }

    /// An item with no intent entry at all passes through unchanged.
    #[test]
    fn no_intent_entry_passes_through_unchanged() {
        let latest = HashMap::new();
        let items = vec![item(Some("qso-a"), "C6AVD K5ARH EM10", 1728.0)];

        let (pivoted, pivots) = pivot_bundle_items(items, &latest);

        assert_eq!(pivoted[0].message_text, "C6AVD K5ARH EM10");
        assert_eq!(pivoted[0].frequency_offset, 1728.0);
        assert!(pivots.is_empty());
    }

    /// Regression test shaped exactly like the SM2LIY/C6AVD live incident:
    /// SM2LIY's bundled frame still holds the pre-advance "R-14" report text
    /// while the QSO has since emitted its closing 73; C6AVD's frame in the
    /// SAME bundle is untouched (no intent recorded for it).
    #[test]
    fn sm2liy_c6avd_incident_shape() {
        let mut latest = HashMap::new();
        latest.insert(
            active_tx_qso_key("sm2liy-qso"),
            intent("SM2LIY K5ARH 73", 693.0),
        );
        let items = vec![
            item(Some("sm2liy-qso"), "SM2LIY K5ARH R-14", 693.0),
            item(Some("c6avd-qso"), "C6AVD K5ARH EM10", 1728.0),
        ];

        let (pivoted, pivots) = pivot_bundle_items(items, &latest);

        assert_eq!(pivoted[0].message_text, "SM2LIY K5ARH 73");
        assert_eq!(pivoted[0].frequency_offset, 693.0);
        assert_eq!(pivoted[1].message_text, "C6AVD K5ARH EM10");
        assert_eq!(pivoted[1].frequency_offset, 1728.0);
        assert_eq!(
            pivots,
            vec![(
                active_tx_qso_key("sm2liy-qso"),
                "SM2LIY K5ARH 73".to_string(),
                693.0
            )]
        );
    }

    /// PAN-136: the coordinator-level fold reproduces the coalescer's
    /// original inline fold exactly, including its `find_map` edge (the key
    /// is the first `Remote` item that HAS one, not the first `Remote`
    /// item's).
    #[test]
    fn pan136_fold_bundle_identity_matches_the_coalescer_rule() {
        use super::fold_bundle_identity;
        use crate::message_bus::TxOrigin::{Local, Remote};
        let l = item(None, "CQ K5ARH EM10", 900.0);
        let a = bound(
            item(Some("qa"), "SM2LIY K5ARH R-14", 1000.0),
            Some("client-A"),
        );
        let b = bound(
            item(Some("qb"), "C6AVD K5ARH EM10", 1600.0),
            Some("client-B"),
        );
        let w = bound(item(Some("qw"), "K1ABC K5ARH -10", 2000.0), None);
        assert_eq!(
            fold_bundle_identity([] as [&TransmitRequestItem; 0]),
            (Local, None)
        );
        assert_eq!(fold_bundle_identity([&l]), (Local, None));
        // Any Remote item makes the bundle Remote; key = first Remote item that HAS one.
        assert_eq!(
            fold_bundle_identity([&l, &b, &a]),
            (Remote, Some("client-B".into()))
        );
        assert_eq!(
            fold_bundle_identity([&w, &a]),
            (Remote, Some("client-A".into()))
        );
        assert_eq!(fold_bundle_identity([&l, &w]), (Remote, None));
    }

    /// PAN-136: the shared conflict predicate has supersede's original truth
    /// table.
    #[test]
    fn pan136_remote_identities_conflict_truth_table() {
        use super::remote_identities_conflict as c;
        use crate::message_bus::TxOrigin::{Local, Remote};
        assert!(c((Remote, Some("a")), (Remote, Some("b"))));
        assert!(c((Remote, None), (Remote, Some("a")))); // WSJT-X UDP vs station agent (PAN-98)
        assert!(!c((Remote, Some("a")), (Remote, Some("a"))));
        assert!(!c((Remote, None), (Remote, None)));
        assert!(!c((Local, None), (Remote, Some("a"))));
    }

    /// PAN-136: identical text and offset, but the intent is now bound to a
    /// remote client: that is a pivot (tombstoned like any other), and the
    /// item takes the intent's binding with it.
    #[test]
    fn pan136_authorization_only_rebind_is_a_bundle_pivot() {
        let mut latest = HashMap::new();
        let mut i = intent("C6AVD K5ARH EM10", 1728.0);
        i.origin = crate::message_bus::TxOrigin::Remote;
        i.remote_client_key_id = Some("client-B".to_string());
        latest.insert(active_tx_qso_key("qso-a"), i);
        let items = vec![item(Some("qso-a"), "C6AVD K5ARH EM10", 1728.0)]; // Local item
        let (pivoted, pivots) = pivot_bundle_items(items, &latest);
        assert_eq!(
            pivots,
            vec![(
                active_tx_qso_key("qso-a"),
                "C6AVD K5ARH EM10".to_string(),
                1728.0
            )]
        );
        assert_eq!(pivoted[0].origin, crate::message_bus::TxOrigin::Remote);
        assert_eq!(pivoted[0].remote_client_key_id.as_deref(), Some("client-B"));
    }

    /// PAN-136: a text pivot replaces the binding atomically with the payload.
    #[test]
    fn pan136_text_pivot_carries_the_intents_binding() {
        let mut latest = HashMap::new();
        let mut i = intent("SM2LIY K5ARH 73", 693.0);
        i.origin = crate::message_bus::TxOrigin::Remote;
        i.remote_client_key_id = Some("client-B".to_string());
        latest.insert(active_tx_qso_key("qso-a"), i);
        let items = vec![bound(
            item(Some("qso-a"), "SM2LIY K5ARH R-14", 693.0),
            Some("client-A"),
        )];
        let (pivoted, pivots) = pivot_bundle_items(items, &latest);
        assert_eq!(
            pivots,
            vec![(
                active_tx_qso_key("qso-a"),
                "SM2LIY K5ARH 73".to_string(),
                693.0
            )]
        );
        assert_eq!(pivoted[0].message_text, "SM2LIY K5ARH 73");
        assert_eq!(pivoted[0].origin, crate::message_bus::TxOrigin::Remote);
        assert_eq!(pivoted[0].remote_client_key_id.as_deref(), Some("client-B"));
    }

    /// PAN-136: an item whose own binding matches its intent's is still not a
    /// pivot, and a manual (`qso_id: None`) item in the same bundle is never
    /// pivoted: comparing each item's OWN binding manufactures no spurious
    /// pivots.
    #[test]
    fn pan136_same_binding_is_still_not_a_pivot() {
        let mut latest = HashMap::new();
        let mut i = intent("SM2LIY K5ARH R-14", 1000.0);
        i.origin = crate::message_bus::TxOrigin::Remote;
        i.remote_client_key_id = Some("client-A".to_string());
        latest.insert(active_tx_qso_key("qa"), i);
        latest.insert(active_tx_qso_key("ql"), intent("C6AVD K5ARH EM10", 1600.0));
        let items = vec![
            bound(
                item(Some("qa"), "SM2LIY K5ARH R-14", 1000.0),
                Some("client-A"),
            ),
            item(Some("ql"), "C6AVD K5ARH EM10", 1600.0),
            item(None, "CQ K5ARH EM10", 900.0),
        ];
        let (pivoted, pivots) = pivot_bundle_items(items, &latest);
        assert!(pivots.is_empty(), "no spurious pivots: {pivots:?}");
        assert_eq!(pivoted[0].origin, crate::message_bus::TxOrigin::Remote);
        assert_eq!(pivoted[0].remote_client_key_id.as_deref(), Some("client-A"));
        assert_eq!(pivoted[1].origin, crate::message_bus::TxOrigin::Local);
        assert_eq!(pivoted[2].origin, crate::message_bus::TxOrigin::Local);
    }

    /// PAN-136: the post-pivot conflict hold anchors on the admitted binding
    /// while a live item still carries it, otherwise on the first live
    /// `Remote` item; not-live and `Local` items are never flagged.
    #[test]
    fn pan136_conflict_mask_prefers_the_admitted_binding() {
        use super::bundle_identity_conflict_mask as mask;
        use crate::message_bus::TxOrigin::{Local, Remote};
        let l = item(None, "CQ K5ARH EM10", 900.0);
        let a = bound(
            item(Some("qa"), "SM2LIY K5ARH R-14", 1000.0),
            Some("client-A"),
        );
        let b = bound(
            item(Some("qb"), "C6AVD K5ARH EM10", 1600.0),
            Some("client-B"),
        );
        let w = bound(item(Some("qw"), "K1ABC K5ARH -10", 2000.0), None);
        let items = vec![l, b, a, w];
        // Admitted binding A is still carried by a live item: it anchors, even though B comes first.
        assert_eq!(
            mask(&items, &[true; 4], (Remote, Some("client-A"))),
            vec![false, true, false, true]
        );
        // Local bundle (no admitted Remote binding): the first live Remote item anchors.
        assert_eq!(
            mask(&items, &[true; 4], (Local, None)),
            vec![false, false, true, true]
        );
        // Not-live items are never flagged and never anchor.
        assert_eq!(
            mask(&items, &[true, false, true, true], (Local, None)),
            vec![false, false, false, true]
        );
        // Admitted binding no longer carried by any live item: fall back to first live Remote.
        assert_eq!(
            mask(
                &items,
                &[true, true, false, true],
                (Remote, Some("client-A"))
            ),
            vec![false, false, false, true]
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pancetta_config::Config;

    // ------------------------------------------------------------------
    // PAN-69: stale-band decode rejection. The shared predicate's full
    // semantic matrix — also the first direct tests of the
    // `is_band_change` comparison family it reuses.
    // ------------------------------------------------------------------

    #[test]
    fn stale_when_captured_dial_is_on_a_different_band() {
        assert!(is_stale_band_decode(Some(7_074_000), 14_074_000)); // 40m vs 20m
    }

    #[test]
    fn not_stale_when_captured_dial_is_on_the_same_band() {
        assert!(!is_stale_band_decode(Some(14_074_200), 14_074_000)); // intra-20m nudge
                                                                      // The case wsjtx_udp's shipped MHz-bucket version gets WRONG today:
                                                                      // 28.5 -> 29.5 MHz is still Band10m (28.0-29.7 MHz).
        assert!(!is_stale_band_decode(Some(28_500_000), 29_500_000));
    }

    #[test]
    fn not_stale_when_captured_dial_is_unknown() {
        assert!(!is_stale_band_decode(None, 14_074_000));
        assert!(!is_stale_band_decode(Some(0), 14_074_000)); // DSP "not yet established" sentinel
    }

    #[test]
    fn not_stale_when_live_dial_is_unknown() {
        // No rig / pre-first-CAT-read: nothing to compare against, never drop.
        assert!(!is_stale_band_decode(Some(7_074_000), 0));
        assert!(!is_stale_band_decode(None, 0));
    }

    #[test]
    fn stale_when_out_of_band_dials_differ_by_threshold() {
        // Neither dial in a known ham band: is_band_change's >=100 kHz fallback.
        assert!(is_stale_band_decode(Some(13_900_000), 14_100_000));
        assert!(!is_stale_band_decode(Some(13_999_000), 14_005_000)); // small wobble
    }

    // ------------------------------------------------------------------
    // Shared audit log (dispensa Q-0051 Phase B): constructed once at
    // startup from `[network.station_agent].audit_log_path`, so the TX
    // worker and the station agent share the same `AuditLog` instead of
    // each building their own.
    // ------------------------------------------------------------------

    async fn build_coordinator(config: Config) -> ApplicationCoordinator {
        let shutdown = Arc::new(AtomicBool::new(false));
        ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    // ------------------------------------------------------------------
    // PAN-270: session restore at coordinator construction. These are the
    // restart simulations — session file on disk in, seeded atomics out.
    // ------------------------------------------------------------------

    /// `build_coordinator` with a `pancetta_home` override so the session
    /// state resolves an isolated temp dir (PAN-194 discipline), never the
    /// real `~/.pancetta`.
    pub(super) async fn build_coordinator_with_home(
        config: Config,
        home: Option<PathBuf>,
    ) -> ApplicationCoordinator {
        let shutdown = Arc::new(AtomicBool::new(false));
        ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(), // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"),
            true, // test-only: assume TOML
            home,
        )
        .await
        .expect("coordinator creation should succeed")
    }

    /// Write a session file into `home/.pancetta/session_state.json`.
    pub(super) fn write_session_file(home: &std::path::Path, contents: &str) -> PathBuf {
        let dir = home.join(".pancetta");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session_state.json");
        std::fs::write(&path, contents).unwrap();
        path
    }

    /// Ticket scenarios 1+2: a saved {AUTO TX, MAX effort} session restores
    /// the TX-mode atomic (generation still 0 — startup is not a transition,
    /// PAN-39) and the effort atomic, and the restored live MAX choice
    /// ignores a config `budget_ms` override (live-choice semantics), so the
    /// first decode window already runs at the MAX preset budget (0 ms).
    #[tokio::test]
    async fn session_restore_seeds_tx_mode_effort_and_budget() {
        let home = tempfile::tempdir().unwrap();
        write_session_file(
            home.path(),
            r#"{"tx_freq_mode":"AUTO","decode_effort":"MAX","decode_effort_config_at_save":"AUTO"}"#,
        );
        let mut config = Config::default();
        config.decoder.effort = pancetta_config::DecodeEffort::Auto;
        config.decoder.budget_ms = Some(5000);

        let coordinator =
            build_coordinator_with_home(config, Some(home.path().to_path_buf())).await;

        assert_eq!(
            pancetta_core::TxFreqMode::from_u8(
                coordinator
                    .tx_freq_mode
                    .load(std::sync::atomic::Ordering::Acquire)
            ),
            pancetta_core::TxFreqMode::Auto
        );
        assert_eq!(
            coordinator
                .tx_freq_mode_generation
                .load(std::sync::atomic::Ordering::Acquire),
            0,
            "startup seeding is not a transition and must not bump the generation (PAN-39)"
        );
        assert_eq!(
            pancetta_config::DecodeEffort::from_u8(
                coordinator
                    .current_decode_effort
                    .load(std::sync::atomic::Ordering::Acquire)
            ),
            pancetta_config::DecodeEffort::Max
        );
        let budget_ms = coordinator.decode_window.read().await.budget_ms();
        assert_eq!(
            budget_ms, 0,
            "a restored live MAX choice must ignore a config budget_ms override"
        );
    }

    /// Ticket scenario 6: a config `[decoder].effort` edit newer than the
    /// saved choice wins at startup, and the file is rewritten without the
    /// saved effort, so every later restart keeps the config value AS config
    /// and honors its `budget_ms` override (Codex P1 on #581).
    #[tokio::test]
    async fn session_config_edit_supersedes_saved_effort_and_rewrites_the_file() {
        let home = tempfile::tempdir().unwrap();
        let path = write_session_file(
            home.path(),
            r#"{"tx_freq_mode":"AUTO","decode_effort":"MAX","decode_effort_config_at_save":"AUTO"}"#,
        );
        let mut config = Config::default();
        config.decoder.effort = pancetta_config::DecodeEffort::Deep;
        config.decoder.budget_ms = Some(5000);

        for restart in ["first", "second"] {
            let coordinator =
                build_coordinator_with_home(config.clone(), Some(home.path().to_path_buf())).await;

            assert_eq!(
                pancetta_config::DecodeEffort::from_u8(
                    coordinator
                        .current_decode_effort
                        .load(std::sync::atomic::Ordering::Acquire)
                ),
                pancetta_config::DecodeEffort::Deep,
                "{restart} restart: the newer config effort must win over the saved MAX"
            );
            assert_eq!(
                coordinator.decode_window.read().await.budget_ms(),
                5000,
                "{restart} restart: a config-derived effort keeps the config budget_ms"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                r#"{"tx_freq_mode":"AUTO","decode_effort":null,"decode_effort_config_at_save":null}"#,
                "{restart} restart: the superseded effort must be dropped from disk"
            );
        }
    }

    /// Ticket scenario 5: a corrupt session file falls back to defaults
    /// (Hold + the config effort) without failing startup.
    #[tokio::test]
    async fn session_corrupt_file_falls_back_to_defaults_without_failing_startup() {
        let home = tempfile::tempdir().unwrap();
        write_session_file(home.path(), "{not json");
        let mut config = Config::default();
        config.decoder.effort = pancetta_config::DecodeEffort::Deep;

        let coordinator =
            build_coordinator_with_home(config, Some(home.path().to_path_buf())).await;

        assert_eq!(
            pancetta_core::TxFreqMode::from_u8(
                coordinator
                    .tx_freq_mode
                    .load(std::sync::atomic::Ordering::Acquire)
            ),
            pancetta_core::TxFreqMode::Hold
        );
        assert_eq!(
            pancetta_config::DecodeEffort::from_u8(
                coordinator
                    .current_decode_effort
                    .load(std::sync::atomic::Ordering::Acquire)
            ),
            pancetta_config::DecodeEffort::Deep,
            "the config value must apply when the saved choices are ignored"
        );
    }

    /// Ticket scenario 4: a first run (no saved session) uses the defaults
    /// and writes no state file.
    #[tokio::test]
    async fn session_first_run_uses_defaults_and_writes_no_state_file() {
        let home = tempfile::tempdir().unwrap();
        let coordinator =
            build_coordinator_with_home(Config::default(), Some(home.path().to_path_buf())).await;

        assert_eq!(
            pancetta_core::TxFreqMode::from_u8(
                coordinator
                    .tx_freq_mode
                    .load(std::sync::atomic::Ordering::Acquire)
            ),
            pancetta_core::TxFreqMode::Hold
        );
        assert_eq!(
            pancetta_config::DecodeEffort::from_u8(
                coordinator
                    .current_decode_effort
                    .load(std::sync::atomic::Ordering::Acquire)
            ),
            pancetta_config::DecodeEffort::Auto
        );
        assert!(
            !home
                .path()
                .join(".pancetta")
                .join("session_state.json")
                .exists(),
            "startup of a first run must write no session file"
        );
    }

    /// PAN-62: `config_path` must reflect whatever the caller actually
    /// resolved (e.g. `main.rs`'s `--config <path>` handling), not a
    /// hardcoded `~/.pancetta/pancetta.toml` -- `tui_relay.rs`'s
    /// SelectDevice/SelectRig/SaveRigBookmark/DeleteRigBookmark handlers
    /// persist here.
    #[tokio::test]
    async fn config_path_reflects_the_constructor_argument() {
        let shutdown = Arc::new(AtomicBool::new(false));
        let custom = std::env::temp_dir().join("pancetta-test-config-path-reflects-arg.toml");
        let coordinator = ApplicationCoordinator::new(
            Config::default(),
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(), // no config warnings
            custom.clone(),
            true, // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed");
        assert_eq!(coordinator.config_path, custom);
    }

    #[tokio::test]
    async fn audit_log_defaults_to_the_standard_path_when_unconfigured() {
        let config = Config::default();
        assert!(
            config.network.station_agent.audit_log_path.is_none(),
            "precondition: default config has no audit_log_path override"
        );
        let coordinator = build_coordinator(config).await;
        assert_eq!(
            coordinator.audit_log().path(),
            &pancetta_agent::audit::audit_path_in(&pancetta_core::data_dir::current()),
            "with no configured path, the shared AuditLog must fall back to \
             the standard default path in the data directory"
        );
    }

    #[tokio::test]
    async fn audit_log_honors_a_configured_path() {
        let mut config = Config::default();
        let custom = std::env::temp_dir().join("pancetta-test-audit-log-honors-path.jsonl");
        config.network.station_agent.audit_log_path = Some(custom.to_string_lossy().to_string());
        let coordinator = build_coordinator(config).await;
        assert_eq!(
            coordinator.audit_log().path(),
            &custom,
            "a configured audit_log_path must be honored by the shared AuditLog"
        );
    }

    #[tokio::test]
    async fn audit_log_clones_share_the_same_path_as_remote_tx_arm_shares_state() {
        // The TX worker and the station agent each hold their own clone of
        // `AuditLog` (it's a cheap PathBuf wrapper, not a shared handle —
        // see its own doc comment), but both clones must resolve to the
        // SAME file so appends from either side land in one log. Mirrors
        // `remote_tx_arm()`'s clone-shares-state guarantee (there, via
        // `Arc<Mutex<_>>`; here, via equal `PathBuf`s).
        let coordinator = build_coordinator(Config::default()).await;
        let a = coordinator.audit_log();
        let b = coordinator.audit_log();
        assert_eq!(a.path(), b.path());
    }

    // ------------------------------------------------------------------
    // Replay predicate — the single gate every outbound integration
    // (Hamlib/PTT, PSKReporter, cqdx.io spots, WSJT-X UDP, per-QSO
    // logbook uploads) consults.
    // ------------------------------------------------------------------

    async fn build_coordinator_with_replay(replay: Option<PathBuf>) -> ApplicationCoordinator {
        let shutdown = Arc::new(AtomicBool::new(false));
        ApplicationCoordinator::new(
            Config::default(),
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            replay,
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    /// Same as [`build_coordinator_with_replay`] but with a caller-supplied
    /// config, for the gates that only differ once a component is configured
    /// ON (remote gateway / station agent).
    pub(super) async fn build_coordinator_with_config_and_replay(
        config: Config,
        replay: Option<PathBuf>,
    ) -> ApplicationCoordinator {
        let shutdown = Arc::new(AtomicBool::new(false));
        ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            replay,
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    /// A station-agent config that `station_agent::station_agent_active`
    /// reports as ACTIVE: enabled, both relay URLs present, and a non-empty
    /// station-local TX allow-list. `station_agent_active` is deliberately
    /// filesystem-free (see its doc), so this is the whole "would want the
    /// display feed" precondition — no real pairing or network needed.
    fn config_with_active_station_agent(key_dir: &std::path::Path) -> Config {
        let mut config = Config::default();
        {
            let sa = &mut config.network.station_agent;
            sa.enabled = true;
            sa.relay_url = Some("wss://relay.invalid/agent".to_string());
            sa.pairing_api_url = Some("https://relay.invalid/api/v1".to_string());
            sa.key_dir = Some(key_dir.to_string_lossy().to_string());
            sa.tx_allow_list = vec!["test-client-key-id".to_string()];
        }
        assert!(
            station_agent::station_agent_active(
                &config.network.station_agent,
                &config.network.cqdx
            ),
            "precondition: this config must make the station agent ACTIVE, \
             otherwise the replay assertions below prove nothing"
        );
        config
    }

    #[tokio::test]
    async fn replay_mode_tracks_the_replay_path() {
        let live = build_coordinator_with_replay(None).await;
        assert!(
            !live.replay_mode(),
            "a normal run must not look like a replay to the outbound gates"
        );
        let replaying =
            build_coordinator_with_replay(Some(PathBuf::from("/some/capture/dir"))).await;
        assert!(
            replaying.replay_mode(),
            "--replay must be visible to every outbound gate"
        );
    }

    /// PAN-125: the WAV-recording decision consults `replay_mode()` and
    /// `no_audio`, so an operator who enabled `[audio.recording]
    /// auto_record = true` still gets no recording in either mode.
    #[tokio::test]
    async fn wav_recording_is_refused_under_replay_and_no_audio_even_when_enabled() {
        let enabled = pancetta_config::RecordingConfig {
            auto_record: true,
            directory: "/tmp/pan125-never".into(),
            ..Default::default()
        };
        let replaying =
            build_coordinator_with_replay(Some(PathBuf::from("/some/capture/dir"))).await;
        assert_eq!(
            replaying.wav_recording(&enabled),
            dsp::WavRecording::SuppressedReplay
        );
        // The helper builds with no_audio = true and no replay.
        let no_audio = build_coordinator(Config::default()).await;
        assert_eq!(
            no_audio.wav_recording(&enabled),
            dsp::WavRecording::SuppressedNoAudio
        );
        assert_eq!(
            no_audio.wav_recording(&Default::default()),
            dsp::WavRecording::DisabledByConfig
        );
    }

    /// Build a coordinator with the given gateway bind/token, start the
    /// display feed, and assert how many `RemoteGateway` tasks
    /// `start_remote_gateway_component` added: 0 when the fail-closed
    /// backstop refuses the config (no token, or a non-loopback bind
    /// without opt-in), 1 when it binds.
    async fn assert_remote_gateway_task_count(
        bind: &str,
        token: Option<&str>,
        expected_added: usize,
    ) {
        let mut config = Config::default();
        config.network.remote_gateway.enabled = true;
        config.network.remote_gateway.bind_addr = bind.into();
        config.network.remote_gateway.auth_token = token.map(str::to_owned);
        let mut coordinator = build_coordinator_with_config_and_replay(config, None).await;
        coordinator.start_display_feed().await.unwrap();
        let before = coordinator
            .named_task_handles
            .iter()
            .filter(|(id, _)| *id == ComponentId::RemoteGateway)
            .count();
        coordinator.start_remote_gateway_component().await.unwrap();
        let after = coordinator
            .named_task_handles
            .iter()
            .filter(|(id, _)| *id == ComponentId::RemoteGateway)
            .count();
        coordinator.shutdown_signal.store(true, Ordering::Release);
        assert_eq!(after, before + expected_added);
    }

    #[tokio::test]
    async fn remote_gateway_does_not_bind_without_auth_token() {
        assert_remote_gateway_task_count("127.0.0.1:0", None, 0).await;
    }

    #[tokio::test]
    async fn remote_gateway_does_not_bind_non_loopback_without_opt_in() {
        assert_remote_gateway_task_count(
            "0.0.0.0:0",
            Some("0123456789abcdef0123456789abcdef0123456789abcdef"),
            0,
        )
        .await;
    }

    #[tokio::test]
    async fn remote_gateway_binds_on_loopback_with_auth_token() {
        assert_remote_gateway_task_count(
            "127.0.0.1:0",
            Some("0123456789abcdef0123456789abcdef0123456789abcdef"),
            1,
        )
        .await;
    }

    /// Round-4 regression: `[network.remote_gateway].enabled = true` under
    /// `--replay` must never bind a listener or feed one, even though
    /// neither `start_display_feed` nor `start_remote_gateway_component`
    /// consult `replay_mode` through the same `config.network.remote_gateway
    /// .enabled` flag every other outbound integration in this list checks.
    /// No `auth_token` is set: the component's `replay_mode()` early return
    /// precedes its config re-validation, so the assertion below is entirely
    /// on replay-mode behavior.
    #[tokio::test]
    async fn replay_mode_suppresses_remote_gateway_even_when_configured_enabled() {
        let mut config = Config::default();
        config.network.remote_gateway.enabled = true;
        config.network.remote_gateway.bind_addr = "127.0.0.1:0".to_string();

        let mut replaying = build_coordinator_with_config_and_replay(
            config,
            Some(PathBuf::from("/some/capture/dir")), // --replay
        )
        .await;
        assert!(replaying.replay_mode());

        replaying
            .start_display_feed()
            .await
            .expect("start_display_feed should not error under replay");
        assert!(
            replaying.display_feed.is_none(),
            "a configured-enabled localhost gateway must not get a display feed under \
             --replay, even with an inert station agent"
        );
        // `start_display_feed`'s drain-path already registered one
        // `RemoteGateway` task (the bus drain) -- capture that count before
        // calling `start_remote_gateway_component` so the next assertion
        // proves the axum server specifically was never spawned, rather
        // than asserting zero tasks overall.
        let remote_gateway_tasks_before = replaying
            .named_task_handles
            .iter()
            .filter(|(id, _)| *id == ComponentId::RemoteGateway)
            .count();

        replaying
            .start_remote_gateway_component()
            .await
            .expect("start_remote_gateway_component should not error under replay");
        let remote_gateway_tasks_after = replaying
            .named_task_handles
            .iter()
            .filter(|(id, _)| *id == ComponentId::RemoteGateway)
            .count();
        assert_eq!(
            remote_gateway_tasks_before, remote_gateway_tasks_after,
            "start_remote_gateway_component must not spawn a listener task under \
             --replay, even with [network.remote_gateway].enabled = true"
        );
    }

    /// Round-5 regression: the replay gate must AND over the WHOLE
    /// `wants_feed` disjunction, not just the localhost-gateway operand.
    ///
    /// The previous shape (`(gateway_enabled && !replay) || station_agent_active`)
    /// left the pump running whenever the station agent was active, and
    /// `start_station_agent_component` then subscribed to it and broadcast
    /// every replayed decode/spectrum/QSO event to its relay peers.
    ///
    /// The LIVE half of this test is what makes it non-vacuous: with the exact
    /// same config and no `--replay`, the feed DOES start — so the replay half
    /// is proving the gate, not proving the config was inert anyway (the flaw
    /// in the round-4 test's station-agent assertion, which used
    /// `Config::default()`).
    #[tokio::test]
    async fn replay_mode_suppresses_display_feed_when_station_agent_is_active() {
        let key_dir = tempfile::tempdir().expect("tempdir");
        let config = config_with_active_station_agent(key_dir.path());

        // Control: no --replay, remote gateway DISABLED — the station agent is
        // the only thing that could want the feed, and it does.
        let mut live = build_coordinator_with_config_and_replay(config.clone(), None).await;
        assert!(!live.config.read().await.network.remote_gateway.enabled);
        live.start_display_feed()
            .await
            .expect("start_display_feed should not error");
        assert!(
            live.display_feed.is_some(),
            "precondition: an active station agent must start the display feed \
             on a live run — otherwise the replay assertion below is vacuous"
        );
        assert!(live.display_feed_enabled.load(Ordering::Relaxed));

        // Under --replay the same config must take the drain path.
        let mut replaying = build_coordinator_with_config_and_replay(
            config,
            Some(PathBuf::from("/some/capture/dir")),
        )
        .await;
        assert!(replaying.replay_mode());
        replaying
            .start_display_feed()
            .await
            .expect("start_display_feed should not error under replay");
        assert!(
            replaying.display_feed.is_none(),
            "an ACTIVE station agent must not start the display feed under \
             --replay: the pump's events are broadcast off-box to relay peers"
        );
        assert!(
            !replaying.display_feed_enabled.load(Ordering::Relaxed),
            "display_feed_enabled must match the computed gate so the additive \
             emit sites reflect reality"
        );
    }

    /// Round-5 regression: `start_station_agent_component` must take its
    /// inert drain-only path under `--replay`, closing the OUTBOUND relay
    /// broadcast AND the INBOUND control-frame surface (`dispatch_action` →
    /// rig/QSO messages) in one move.
    ///
    /// Observable proof, without any pairing or network: the live path reaches
    /// `AgentIdentity::load_or_generate`, which PERSISTS freshly generated keys
    /// into `key_dir` (it then goes inert at the unpaired check). The replay
    /// path returns before that, so `key_dir` stays empty — i.e. the component
    /// bailed out before touching key material, let alone dialing the relay.
    #[tokio::test]
    async fn replay_mode_forces_station_agent_onto_its_inert_path() {
        fn key_files(dir: &std::path::Path) -> usize {
            std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
        }

        // Control: live run with the same config gets as far as key material.
        let live_keys = tempfile::tempdir().expect("tempdir");
        let mut live = build_coordinator_with_config_and_replay(
            config_with_active_station_agent(live_keys.path()),
            None,
        )
        .await;
        live.start_station_agent_component()
            .await
            .expect("start_station_agent_component should not error");
        assert!(
            key_files(live_keys.path()) > 0,
            "precondition: a live run must reach identity load/generate (which \
             persists keys) — otherwise the replay assertion below is vacuous"
        );

        // Replay: bail out before key material, before the relay connection.
        let replay_keys = tempfile::tempdir().expect("tempdir");
        let mut replaying = build_coordinator_with_config_and_replay(
            config_with_active_station_agent(replay_keys.path()),
            Some(PathBuf::from("/some/capture/dir")),
        )
        .await;
        assert!(replaying.replay_mode());
        replaying
            .start_station_agent_component()
            .await
            .expect("start_station_agent_component should not error under replay");
        assert_eq!(
            key_files(replay_keys.path()),
            0,
            "under --replay the station agent must return before loading agent \
             identity keys — no relay session, so no outbound broadcast of \
             replayed decodes and no inbound control frames"
        );
        assert!(
            replaying.station_agent_poll.is_none(),
            "the cqdx authorizations poll task must not be spawned under --replay"
        );
        assert_eq!(
            replaying
                .named_task_handles
                .iter()
                .filter(|(id, _)| *id == ComponentId::StationAgent)
                .count(),
            1,
            "exactly one StationAgent task (the no-op bus drain) must be \
             registered — the same shape as the disabled path"
        );
    }

    /// Round-8 regression: shutdown's DIRECT rigctld PTT-off (`shutdown.rs`)
    /// opens its own TCP connection to the configured rigctld endpoint,
    /// independent of this process's Hamlib component. Under `--replay`,
    /// Hamlib is never started, so that write would land on whatever *else*
    /// owns the endpoint (another app, or a real live pancetta) and unkey a
    /// transmission this demo never started — an outbound write to real radio
    /// hardware from a replay run.
    ///
    /// The LIVE half is what makes this non-vacuous: with the same
    /// `[rig.interface].enabled = true` config and no `--replay`, the gate
    /// still opens, so the safety net for normal operation is unchanged.
    #[tokio::test]
    async fn replay_mode_suppresses_shutdown_direct_rigctld_ptt_off() {
        let mut config = Config::default();
        config.rig.interface.enabled = true;

        let live = build_coordinator_with_config_and_replay(config.clone(), None).await;
        assert!(
            live.wants_direct_rigctld_ptt_off().await,
            "precondition: a live run with rig enabled must still send the direct \
             shutdown PTT-off — otherwise the replay assertion below is vacuous"
        );

        let replaying = build_coordinator_with_config_and_replay(
            config,
            Some(PathBuf::from("/some/capture/dir")),
        )
        .await;
        assert!(replaying.replay_mode());
        assert!(
            !replaying.wants_direct_rigctld_ptt_off().await,
            "under --replay shutdown must not dial rigctld: this process never \
             started rig control, so the PTT it would unkey belongs to someone else"
        );

        // And rig-disabled stays skipped on a live run, as before.
        let rig_off = build_coordinator_with_config_and_replay(Config::default(), None).await;
        assert!(!rig_off.config.read().await.rig.interface.enabled);
        assert!(!rig_off.wants_direct_rigctld_ptt_off().await);
    }

    // ------------------------------------------------------------------
    // DspTiming derivation — FT8 byte-identical regression guard + FT4.
    // ------------------------------------------------------------------

    #[test]
    fn derive_dsp_timing_ft8_byte_identical() {
        // HARD REGRESSION INVARIANT: FT8 must yield exactly today's values.
        let t = derive_dsp_timing(&pancetta_ft8::ProtocolParams::ft8());
        // window_seconds = 79 * 0.16 = 12.64 → 12.64 * 12000 = 151_680.
        assert_eq!(t.window_samples, 151_680);
        // decode_phase = 15.0 - 2.0 = 13.0s.
        assert_eq!(t.decode_phase, SignedDuration::from_secs(13));
        // overlap = 15.0 * 12000 = 180_000 (= FT8_SAMPLE_RATE * 15).
        assert_eq!(t.overlap_samples, FT8_SAMPLE_RATE * 15);
        assert_eq!(t.overlap_samples, 180_000);
        // slot_ns = 15e9.
        assert_eq!(t.slot_ns, 15_000_000_000);
    }

    #[test]
    fn derive_dsp_timing_ft4() {
        let t = derive_dsp_timing(&pancetta_ft8::ProtocolParams::ft4());
        // window_seconds = 105 * 0.048 = 5.04 → 5.04 * 12000 = 60_480.
        assert_eq!(t.window_samples, 60_480);
        // decode_phase = 7.5 - 1.0 = 6.5s = 6_500ms.
        assert_eq!(t.decode_phase, SignedDuration::from_millis(6_500));
        // overlap = 7.5 * 12000 = 90_000 (= FT8_SAMPLE_RATE * 7.5).
        assert_eq!(t.overlap_samples, 90_000);
        // slot_ns = 7.5e9.
        assert_eq!(t.slot_ns, 7_500_000_000);
    }

    // ------------------------------------------------------------------
    // Cross-seam composition: derive_dsp_timing + Protocol::slot_ns +
    // the slot.rs `_with_period` helpers must compose into one
    // self-consistent grid (7.5s for FT4, 15s for FT8). This is the
    // end-to-end "FT8 unchanged + FT4 7.5s grid" regression guard the
    // FT4 plan (Task 8) calls for. It replicates the EXACT production
    // parity-stamping seam in `coordinator/ft8.rs`:
    //     slot_start = window_received_utc - decode_phase;
    //     parity     = SlotParity::of_with_period(slot_start, slot_ns);
    // so a window received `decode_phase` past a slot boundary recovers
    // the correct slot start + parity on the protocol's own grid.
    //
    // Wall-clock-free: `now` is a fixed timestamp (the same 2026-01-01
    // 00:00:00 UTC reference used by tx.rs::schedule_tx_tests — its
    // unix timestamp 1767225600 is divisible by both 15 and 7.5, so
    // slot 0 is Even on both grids).
    // ------------------------------------------------------------------

    /// Reference epoch: 2026-01-01 00:00:00 UTC (= 1767225600s), the same
    /// instant tx.rs::schedule_tx_tests uses. Slot 0 is Even on the 15s
    /// AND the 7.5s grid.
    fn epoch_at(seconds: f64) -> UtcTimestamp {
        let base = UtcTimestamp::from_ymd_hms(2026, 1, 1, 0, 0, 0).unwrap();
        base + SignedDuration::from_nanos((seconds * 1_000_000_000.0) as i64)
    }

    /// Recover (slot_start, parity) from a window received `decode_phase`
    /// past a slot boundary — the exact arithmetic the FT8 hot loop runs
    /// at `coordinator/ft8.rs:654-656`.
    fn recover_slot(
        window_received: UtcTimestamp,
        t: &DspTiming,
    ) -> (UtcTimestamp, pancetta_core::slot::SlotParity) {
        let slot_start = window_received - t.decode_phase;
        let parity = pancetta_core::slot::SlotParity::of_with_period(slot_start, t.slot_ns);
        (slot_start, parity)
    }

    #[test]
    fn ft4_timing_seam_composes_to_7_5s_grid() {
        // FT4: derive timing, then walk several consecutive 7.5s slots and
        // assert the decode-phase recovery lands on the right grid boundary
        // with alternating parity. Slot 0 (:00.0) Even, slot 1 (:07.5) Odd,
        // slot 2 (:15.0) Even, slot 3 (:22.5) Odd.
        let t = derive_dsp_timing(&pancetta_ft8::ProtocolParams::ft4());
        assert_eq!(t.slot_ns, 7_500_000_000);
        // Protocol::slot_ns agrees with the derived value (single source).
        assert_eq!(t.slot_ns, pancetta_ft8::Protocol::Ft4.slot_ns());

        let decode_phase_secs = t.decode_phase.as_nanos_i64().unwrap() as f64 / 1e9;
        assert!((decode_phase_secs - 6.5).abs() < 1e-9);

        // For each slot k, a window received at slot_start + decode_phase
        // must recover slot_start and the parity matching k.
        for k in 0..4 {
            let slot_start_secs = k as f64 * 7.5;
            let window_received = epoch_at(slot_start_secs + decode_phase_secs);
            let (recovered_start, parity) = recover_slot(window_received, &t);
            assert_eq!(
                recovered_start,
                epoch_at(slot_start_secs),
                "FT4 slot {k}: decode_phase recovery must land on the 7.5s boundary"
            );
            let expected = if k % 2 == 0 {
                pancetta_core::slot::SlotParity::Even
            } else {
                pancetta_core::slot::SlotParity::Odd
            };
            assert_eq!(parity, expected, "FT4 slot {k}: parity mismatch");
            // Cross-check against the canonical slot-start helper on the
            // SAME grid (window_received still sits inside slot k).
            assert_eq!(
                pancetta_core::slot::current_slot_start_with_period(window_received, t.slot_ns),
                epoch_at(slot_start_secs),
                "FT4 slot {k}: current_slot_start_with_period disagrees"
            );
        }
    }

    #[test]
    fn ft8_timing_seam_byte_identical_to_legacy_grid() {
        // HARD REGRESSION INVARIANT: FT8 timing composed through the same
        // seam must reproduce today's 15s grid AND match the FT8 wrapper
        // helpers (SlotParity::of / current_slot_start, which hardcode
        // SLOT_NS) exactly. Slot 0 (:00) Even, slot 1 (:15) Odd, etc.
        let t = derive_dsp_timing(&pancetta_ft8::ProtocolParams::ft8());
        assert_eq!(t.slot_ns, pancetta_core::slot::SLOT_NS);
        assert_eq!(t.slot_ns, pancetta_ft8::Protocol::Ft8.slot_ns());
        assert_eq!(t.decode_phase, SignedDuration::from_secs(13));

        for k in 0..4 {
            let slot_start_secs = k as f64 * 15.0;
            let window_received = epoch_at(slot_start_secs + 13.0);
            let (recovered_start, parity) = recover_slot(window_received, &t);
            assert_eq!(recovered_start, epoch_at(slot_start_secs));
            // The period-generic recovery must agree byte-for-byte with the
            // FT8-hardcoded wrapper used before FT4 wiring landed.
            let legacy_parity = pancetta_core::slot::SlotParity::of(recovered_start);
            assert_eq!(
                parity, legacy_parity,
                "FT8 slot {k}: parity drift vs legacy"
            );
            assert_eq!(
                pancetta_core::slot::current_slot_start(window_received),
                epoch_at(slot_start_secs),
                "FT8 slot {k}: current_slot_start drift"
            );
            let expected = if k % 2 == 0 {
                pancetta_core::slot::SlotParity::Even
            } else {
                pancetta_core::slot::SlotParity::Odd
            };
            assert_eq!(parity, expected);
        }
    }

    #[test]
    fn ft4_grid_is_twice_as_dense_as_ft8() {
        // A direct contrast: at the same instant past a boundary, FT8 and
        // FT4 recover DIFFERENT slot starts because the grids differ. At
        // :15.0 exactly, FT8 is at the slot-1 boundary (Odd) while FT4 is
        // at its slot-2 boundary (Even) — proving the 7.5s grid is live,
        // not a relabeled 15s grid.
        let ft8 = derive_dsp_timing(&pancetta_ft8::ProtocolParams::ft8());
        let ft4 = derive_dsp_timing(&pancetta_ft8::ProtocolParams::ft4());
        // window received exactly decode_phase past the :15.0 boundary on
        // each grid.
        let ft8_recv = epoch_at(15.0 + 13.0);
        let ft4_recv = epoch_at(15.0 + 6.5);
        let (ft8_start, ft8_par) = recover_slot(ft8_recv, &ft8);
        let (ft4_start, ft4_par) = recover_slot(ft4_recv, &ft4);
        assert_eq!(ft8_start, epoch_at(15.0));
        assert_eq!(ft4_start, epoch_at(15.0));
        assert_eq!(ft8_par, pancetta_core::slot::SlotParity::Odd);
        assert_eq!(ft4_par, pancetta_core::slot::SlotParity::Even);
        assert_ne!(ft8.slot_ns, ft4.slot_ns);
        assert_eq!(ft8.slot_ns, 2 * ft4.slot_ns);
    }

    #[test]
    fn protocol_from_mode_maps_ft8_and_ft4() {
        assert_eq!(
            protocol_from_mode(pancetta_config::OperatingMode::Ft8),
            pancetta_ft8::Protocol::Ft8
        );
        assert_eq!(
            protocol_from_mode(pancetta_config::OperatingMode::Ft4),
            pancetta_ft8::Protocol::Ft4
        );
    }

    #[test]
    fn active_protocol_reads_live_from_atomic() {
        use std::sync::atomic::{AtomicU8, Ordering};
        let atomic = Arc::new(AtomicU8::new(pancetta_config::OperatingMode::Ft8.as_u8()));
        assert_eq!(
            protocol_from_mode(pancetta_config::OperatingMode::from_u8(
                atomic.load(Ordering::Relaxed)
            )),
            pancetta_ft8::Protocol::Ft8
        );
        atomic.store(
            pancetta_config::OperatingMode::Ft4.as_u8(),
            Ordering::Relaxed,
        );
        assert_eq!(
            protocol_from_mode(pancetta_config::OperatingMode::from_u8(
                atomic.load(Ordering::Relaxed)
            )),
            pancetta_ft8::Protocol::Ft4
        );
    }

    #[test]
    fn mode_str_maps_each_operating_mode() {
        assert_eq!(mode_str(pancetta_config::OperatingMode::Ft8), "FT8");
        assert_eq!(mode_str(pancetta_config::OperatingMode::Ft4), "FT4");
        assert_eq!(mode_str(pancetta_config::OperatingMode::Ft2), "FT2");
    }

    #[tokio::test]
    async fn test_coordinator_creation() {
        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));

        let coordinator = ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await;

        assert!(coordinator.is_ok());
    }

    #[tokio::test]
    async fn recent_failure_window_is_seeded_from_config() {
        let mut config = Config::default();
        config.autonomous.recent_failure_window_secs = 0;
        let shutdown = Arc::new(AtomicBool::new(false));

        let coordinator = ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await;

        let coordinator = coordinator.unwrap();
        coordinator.cached_lookup.record_failure("DL1ABC");
        use pancetta_qso::priority::WorkedStationLookup;
        assert!(!coordinator.cached_lookup.is_recent_failure("DL1ABC"));
    }

    /// Regression test for the blank-TX-placement-instrument bug: the FT8
    /// pipeline (started by `start_pipeline()`, before
    /// `start_autonomous_component()` runs) clones `waterfall_to_auto_tx` by
    /// value. If that field were still `None` at construction time (as it
    /// was when the channel was created lazily inside
    /// `start_autonomous_component`), the FT8 thread's clone would be
    /// permanently `None` and waterfall rows would never reach the
    /// autonomous operator's spectral snapshot — so `placement_snapshot()`
    /// would always return `None` and the TX-placement instrument (which
    /// replaced the waterfall in Operate/Hunt/Run views) would render blank
    /// forever, regardless of how long the station ran. Asserts the channel
    /// is already `Some` immediately after `new()`, before any component —
    /// autonomous included — has started.
    #[tokio::test]
    async fn waterfall_to_auto_channel_is_wired_before_any_component_starts() {
        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));

        let coordinator = ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed");

        assert!(
            coordinator.waterfall_to_auto_tx.is_some(),
            "waterfall_to_auto_tx must be Some at construction time, before \
             start_pipeline() spawns the FT8 thread that clones it"
        );
        coordinator
            .waterfall_to_auto_tx
            .as_ref()
            .unwrap()
            .send(vec![vec![0.5]])
            .unwrap();
        assert_eq!(
            coordinator.waterfall_to_auto_rx.try_recv().ok(),
            Some(vec![vec![0.5]]),
            "the coordinator's receiver is the other end of the sender the \
             FT8 thread clones"
        );
    }

    /// Regression test for the hb-062 FP-filter dead-code bug: the FT8
    /// pipeline (started by `start_pipeline()`, well before the production
    /// FP filter is built later in `run()`) used to clone `self.fp_filter`
    /// by value while it was still `None` — permanently disabling the
    /// filter for the life of the process, since a plain `Option` clone
    /// captures a snapshot, not a live view. `fp_filter` is now a shared
    /// `Arc<RwLock<Option<...>>>` so a clone taken at construction time
    /// (before any filter is built) still observes a later write through
    /// the same lock. This pins that contract directly, independent of the
    /// full `run()`/cqdx-bridge startup sequence.
    #[tokio::test]
    async fn fp_filter_write_is_visible_through_a_clone_taken_before_the_write() {
        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));

        let coordinator = ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed");

        // Simulates start_ft8_pipeline() cloning the Arc at thread-spawn
        // time, before any filter has been built.
        let early_clone = coordinator.fp_filter.clone();
        assert!(
            early_clone.read().unwrap().is_none(),
            "filter should be unbuilt at construction time"
        );

        // Simulates run()'s later `*self.fp_filter.write().unwrap() = ...`
        // once the production filter is actually built.
        let filter = pancetta_qso::callsign_continuity::build_filter_with_seed(
            None,
            std::collections::HashSet::new(),
            vec!["W1AW".to_string()],
            500,
            5,
        )
        .expect("filter should build with a seed callsign");
        *coordinator.fp_filter.write().unwrap() = Some(std::sync::Arc::new(filter));

        assert!(
            early_clone.read().unwrap().is_some(),
            "a clone taken before the write must observe the later write \
             through the shared lock — this is the fix for the dead-filter \
             bug (a plain Option clone would still be None here)"
        );
    }

    #[tokio::test]
    async fn test_coordinator_config() {
        let config = CoordinatorConfig::default();

        assert_eq!(config.startup_timeout, Duration::from_secs(30));
        assert_eq!(config.shutdown_timeout, Duration::from_secs(10));
        assert!(config.message_buffer_size > 0);
    }

    #[test]
    fn test_resample_identity() {
        let input = vec![1.0, 2.0, 3.0, 4.0];
        let output = resample_linear(&input, 48000, 48000);
        assert_eq!(output.len(), 4);
    }

    #[test]
    fn test_resample_downsample() {
        let input: Vec<f32> = (0..48000).map(|i| (i as f32 / 48000.0).sin()).collect();
        let output = resample_linear(&input, 48000, 12000);
        // Should be approximately 12000 samples
        assert!((output.len() as i64 - 12000).abs() <= 1);
    }

    #[tokio::test]
    async fn test_wav_playback_decodes_messages() {
        // Use a known WAV fixture from the FT8 test suite
        let wav_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../pancetta-ft8/tests/fixtures/wav/wsjt/210703_133430.wav");

        if !wav_path.exists() {
            eprintln!(
                "Skipping WAV playback test: fixture not found at {:?}",
                wav_path
            );
            return;
        }

        let config = Config::default();
        let shutdown = Arc::new(AtomicBool::new(false));

        let coordinator = ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            Some(wav_path),
            None, // no replay
            None, // no test-tx
            1500.0,
            shutdown,
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed");

        // run_wav_playback exits after decoding -- should not error
        let result = coordinator.run().await;
        assert!(
            result.is_ok(),
            "WAV playback should succeed: {:?}",
            result.err()
        );
    }

    // ------------------------------------------------------------------
    // try_switch_operating_mode — gated on active_tx_qsos being empty.
    // ------------------------------------------------------------------

    #[test]
    fn try_switch_operating_mode_refuses_with_active_qso() {
        let active_tx_qsos = Arc::new(std::sync::RwLock::new(std::collections::HashSet::from([
            "W1ABC-14074000".to_string(),
        ])));
        let decode_window = Arc::new(tokio::sync::RwLock::new(DecodeWindowConfig::new(
            Ft8Config::default(),
            0,
        )));
        let active_protocol_mode = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::OperatingMode::Ft8.as_u8(),
        ));
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(15_000_000_000));
        let active_decode_phase_ns = Arc::new(std::sync::atomic::AtomicI64::new(13_000_000_000));
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::DecodeEffort::Standard.as_u8(),
        ));
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));

        let result = try_switch_operating_mode(
            pancetta_config::OperatingMode::Ft4,
            &active_tx_qsos,
            &decode_window,
            &active_protocol_mode,
            &active_slot_ns,
            &active_decode_phase_ns,
            &current_decode_effort,
            &resolved_hardware_tier,
        );

        assert!(matches!(result, Err(ModeSwitchError::QsosActive(1))));
        // Nothing was touched.
        assert_eq!(
            active_protocol_mode.load(Ordering::Relaxed),
            pancetta_config::OperatingMode::Ft8.as_u8()
        );
        assert_eq!(active_slot_ns.load(Ordering::Relaxed), 15_000_000_000);
    }

    #[cfg(not(feature = "ft2"))]
    #[tokio::test]
    async fn runtime_mode_cycle_without_ft2() {
        use pancetta_config::OperatingMode::{Ft2, Ft4, Ft8};
        use pancetta_ft8::Protocol;
        assert_runtime_mode_cycle(&[
            (Ft4, Protocol::Ft4, "FT4"),
            (Ft8, Protocol::Ft8, "FT8"),
            (Ft4, Protocol::Ft4, "FT4"),
            (Ft8, Protocol::Ft8, "FT8"),
        ])
        .await;
        assert_eq!(next_operating_mode(Ft2), Ft8);
    }

    #[cfg(feature = "ft2")]
    #[tokio::test]
    async fn runtime_mode_cycle_with_ft2() {
        use pancetta_config::OperatingMode::{Ft2, Ft4, Ft8};
        use pancetta_ft8::Protocol;
        assert_runtime_mode_cycle(&[
            (Ft4, Protocol::Ft4, "FT4"),
            (Ft2, Protocol::Ft2, "FT2"),
            (Ft8, Protocol::Ft8, "FT8"),
            (Ft4, Protocol::Ft4, "FT4"),
            (Ft2, Protocol::Ft2, "FT2"),
            (Ft8, Protocol::Ft8, "FT8"),
        ])
        .await;
    }

    async fn assert_runtime_mode_cycle(
        expected: &[(pancetta_config::OperatingMode, pancetta_ft8::Protocol, &str)],
    ) {
        let active_tx_qsos = Arc::new(std::sync::RwLock::new(std::collections::HashSet::new()));
        let decode_window = Arc::new(tokio::sync::RwLock::new(DecodeWindowConfig::new(
            Ft8Config::default(),
            0,
        )));
        let active_protocol_mode = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::OperatingMode::Ft8.as_u8(),
        ));
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(15_000_000_000));
        let active_decode_phase_ns = Arc::new(std::sync::atomic::AtomicI64::new(13_000_000_000));
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::DecodeEffort::Standard.as_u8(),
        ));
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));

        for &(expected_mode, expected_protocol, expected_label) in expected {
            let current = pancetta_config::OperatingMode::from_u8(
                active_protocol_mode.load(Ordering::Relaxed),
            );
            let next = next_operating_mode(current);
            assert_eq!(next, expected_mode);
            try_switch_operating_mode(
                next,
                &active_tx_qsos,
                &decode_window,
                &active_protocol_mode,
                &active_slot_ns,
                &active_decode_phase_ns,
                &current_decode_effort,
                &resolved_hardware_tier,
            )
            .expect("idle mode switch");
            let selected = pancetta_config::OperatingMode::from_u8(
                active_protocol_mode.load(Ordering::Relaxed),
            );
            assert_eq!(selected, expected_mode);
            assert_eq!(mode_str(selected), expected_label);
            assert_eq!(decode_window.read().await.ft8().protocol, expected_protocol);
            let timing = derive_dsp_timing(&pancetta_ft8::ProtocolParams::from_protocol(
                expected_protocol,
            ));
            assert_eq!(active_slot_ns.load(Ordering::Relaxed), timing.slot_ns);
            assert_eq!(
                active_decode_phase_ns.load(Ordering::Relaxed),
                timing.decode_phase.as_nanos_i64().unwrap(),
            );
        }
    }

    #[tokio::test]
    async fn try_switch_operating_mode_succeeds_when_idle() {
        let active_tx_qsos = Arc::new(std::sync::RwLock::new(std::collections::HashSet::new()));
        let decode_window = Arc::new(tokio::sync::RwLock::new(DecodeWindowConfig::new(
            Ft8Config::default(),
            0,
        )));
        let active_protocol_mode = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::OperatingMode::Ft8.as_u8(),
        ));
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(15_000_000_000));
        let active_decode_phase_ns = Arc::new(std::sync::atomic::AtomicI64::new(13_000_000_000));
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::DecodeEffort::Standard.as_u8(),
        ));
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));

        let result = try_switch_operating_mode(
            pancetta_config::OperatingMode::Ft4,
            &active_tx_qsos,
            &decode_window,
            &active_protocol_mode,
            &active_slot_ns,
            &active_decode_phase_ns,
            &current_decode_effort,
            &resolved_hardware_tier,
        );

        assert!(result.is_ok());
        assert_eq!(
            active_protocol_mode.load(Ordering::Relaxed),
            pancetta_config::OperatingMode::Ft4.as_u8()
        );
        assert_eq!(active_slot_ns.load(Ordering::Relaxed), 7_500_000_000);
        assert_eq!(
            decode_window.read().await.ft8().protocol,
            pancetta_ft8::Protocol::Ft4
        );
    }

    /// PAN-157 round-3 review finding regression: a station on `Max` that
    /// switches protocol away from FT8 must not carry the FT8-only
    /// multipass override into the new protocol.
    #[tokio::test]
    async fn switching_away_from_ft8_clears_the_ft8_only_multipass_override() {
        let active_tx_qsos = Arc::new(std::sync::RwLock::new(std::collections::HashSet::new()));
        let decode_window = Arc::new(tokio::sync::RwLock::new(DecodeWindowConfig::new(
            Ft8Config {
                max_decode_passes: 2,
                time_varying_subtraction_enabled: true,
                ..Ft8Config::default()
            },
            0,
        )));
        let active_protocol_mode = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::OperatingMode::Ft8.as_u8(),
        ));
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(15_000_000_000));
        let active_decode_phase_ns = Arc::new(std::sync::atomic::AtomicI64::new(13_000_000_000));
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::DecodeEffort::Max.as_u8(),
        ));
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));

        let result = try_switch_operating_mode(
            pancetta_config::OperatingMode::Ft4,
            &active_tx_qsos,
            &decode_window,
            &active_protocol_mode,
            &active_slot_ns,
            &active_decode_phase_ns,
            &current_decode_effort,
            &resolved_hardware_tier,
        );

        assert!(result.is_ok());
        let guard = decode_window.read().await;
        let cfg = guard.ft8();
        assert_eq!(cfg.protocol, pancetta_ft8::Protocol::Ft4);
        assert_eq!(
            cfg.max_decode_passes, 1,
            "FT8-only Max override must be cleared on switching to FT4"
        );
        assert!(
            !cfg.time_varying_subtraction_enabled,
            "FT8-only Max override must be cleared on switching to FT4"
        );
    }

    /// Round-12 review finding regression: a mode switch never touches
    /// the published budget, so a station on `Max` with an explicit,
    /// too-small `[decoder].budget_ms` already published
    /// (simulated here directly, as a live config-loaded station would
    /// have it) must NOT get the multipass override re-enabled just by
    /// switching (back) into FT8 — the guessed-`None` bug would have
    /// enabled it here despite the real budget being unable to afford it.
    #[tokio::test]
    async fn switching_into_ft8_honors_an_already_bounded_budget_atomic() {
        let active_tx_qsos = Arc::new(std::sync::RwLock::new(std::collections::HashSet::new()));
        // Simulates an explicit `[decoder].budget_ms = 250` already
        // published at startup -- smaller than the FT8 ceiling (2000ms).
        let decode_window = Arc::new(tokio::sync::RwLock::new(DecodeWindowConfig::new(
            Ft8Config {
                protocol: pancetta_ft8::Protocol::Ft4,
                ..Ft8Config::default()
            },
            250,
        )));
        let active_protocol_mode = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::OperatingMode::Ft4.as_u8(),
        ));
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(7_500_000_000));
        let active_decode_phase_ns = Arc::new(std::sync::atomic::AtomicI64::new(6_500_000_000));
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::DecodeEffort::Max.as_u8(),
        ));
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));

        let result = try_switch_operating_mode(
            pancetta_config::OperatingMode::Ft8,
            &active_tx_qsos,
            &decode_window,
            &active_protocol_mode,
            &active_slot_ns,
            &active_decode_phase_ns,
            &current_decode_effort,
            &resolved_hardware_tier,
        );

        assert!(result.is_ok());
        let guard = decode_window.read().await;
        let cfg = guard.ft8();
        assert_eq!(cfg.protocol, pancetta_ft8::Protocol::Ft8);
        assert_eq!(
            cfg.max_decode_passes, 1,
            "the already-bounded 250ms published budget can't afford the \
             second pass, even though the mode switch landed on FT8 \
             while the preset is Max"
        );
        assert!(!cfg.time_varying_subtraction_enabled);
        // The mode switch itself must not have touched the budget.
        assert_eq!(
            guard.budget_ms(),
            250,
            "try_switch_operating_mode must never change the published budget"
        );
    }

    #[test]
    fn try_switch_operating_mode_reports_unavailable_on_poisoned_lock() {
        let active_tx_qsos = Arc::new(std::sync::RwLock::new(std::collections::HashSet::new()));
        let decode_window = Arc::new(tokio::sync::RwLock::new(DecodeWindowConfig::new(
            Ft8Config::default(),
            0,
        )));
        let active_protocol_mode = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::OperatingMode::Ft8.as_u8(),
        ));
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(15_000_000_000));
        let active_decode_phase_ns = Arc::new(std::sync::atomic::AtomicI64::new(13_000_000_000));
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::DecodeEffort::Standard.as_u8(),
        ));
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));

        // Poison the lock by panicking while holding a write guard.
        let poison_target = Arc::clone(&active_tx_qsos);
        let _ = std::thread::spawn(move || {
            let _guard = poison_target.write().unwrap();
            panic!("intentional poison for test");
        })
        .join();

        let result = try_switch_operating_mode(
            pancetta_config::OperatingMode::Ft4,
            &active_tx_qsos,
            &decode_window,
            &active_protocol_mode,
            &active_slot_ns,
            &active_decode_phase_ns,
            &current_decode_effort,
            &resolved_hardware_tier,
        );

        assert!(matches!(result, Err(ModeSwitchError::QsoSetUnavailable)));
    }

    /// PAN-164 (Current State §3 of the plan): an FT4->FT8 switch while on
    /// `Max` must pair FT8's just-enabled second pass with FT8's 2000ms
    /// ceiling, never FT4's 800ms. The hot loop takes the ceiling from
    /// the protocol of the decoder it actually built, read in the same
    /// `try_read()` as the budget, so no separate atomic can tear it.
    #[tokio::test]
    async fn mode_switch_publish_pairs_the_ceiling_with_the_protocol() {
        use super::ft8::{refresh_decode_window, AppliedDecodeWindow, DecodeWindowRefresh};

        let active_tx_qsos = Arc::new(std::sync::RwLock::new(std::collections::HashSet::new()));
        let mut ft4_on_max = DecodeWindowConfig::new(
            Ft8Config {
                protocol: pancetta_ft8::Protocol::Ft4,
                ..Ft8Config::default()
            },
            0,
        );
        ft4_on_max.publish_effort(
            pancetta_config::DecodeEffort::Max,
            pancetta_ft8::tier_probe::HardwareTier::Fast,
            0,
        );
        assert_eq!(ft4_on_max.ft8().max_decode_passes, 1, "sanity: FT4 on Max");
        let mut applied = AppliedDecodeWindow::of(&ft4_on_max);
        assert_eq!(applied.effective_budget_ms(), 800);
        let decode_window = Arc::new(tokio::sync::RwLock::new(ft4_on_max));
        let active_protocol_mode = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::OperatingMode::Ft4.as_u8(),
        ));
        let active_slot_ns = Arc::new(std::sync::atomic::AtomicI64::new(7_500_000_000));
        let active_decode_phase_ns = Arc::new(std::sync::atomic::AtomicI64::new(6_500_000_000));
        let current_decode_effort = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_config::DecodeEffort::Max.as_u8(),
        ));
        let resolved_hardware_tier = Arc::new(std::sync::atomic::AtomicU8::new(
            pancetta_ft8::tier_probe::HardwareTier::Fast.as_u8(),
        ));

        let result = try_switch_operating_mode(
            pancetta_config::OperatingMode::Ft8,
            &active_tx_qsos,
            &decode_window,
            &active_protocol_mode,
            &active_slot_ns,
            &active_decode_phase_ns,
            &current_decode_effort,
            &resolved_hardware_tier,
        );
        assert!(result.is_ok());

        // A writer holding the window across the hot loop's refresh: the
        // loop keeps the whole previous FT4 window (decoder, budget,
        // ceiling), never FT8's passes under FT4's ceiling.
        {
            let held = decode_window.try_write().expect("uncontended");
            let refresh = refresh_decode_window(&decode_window, &mut applied, |_| {
                panic!("no rebuild may run while a writer holds the window")
            });
            assert_eq!(refresh, DecodeWindowRefresh::<()>::Busy);
            assert_eq!(applied.rebuild_key.protocol, pancetta_ft8::Protocol::Ft4);
            assert_eq!(applied.rebuild_key.max_decode_passes, 1);
            assert_eq!(applied.effective_budget_ms(), 800);
            drop(held);
        }

        let refresh = refresh_decode_window(&decode_window, &mut applied, |cfg| {
            assert_eq!(cfg.protocol, pancetta_ft8::Protocol::Ft8);
            Ok::<_, ()>(())
        });
        assert_eq!(refresh, DecodeWindowRefresh::Rebuilt);
        assert_eq!(applied.rebuild_key.protocol, pancetta_ft8::Protocol::Ft8);
        assert_eq!(applied.rebuild_key.max_decode_passes, 2);
        assert_eq!(
            applied.effective_budget_ms(),
            2000,
            "FT8's second pass must run under FT8's ceiling, never FT4's 800ms"
        );
    }

    #[test]
    fn restart_policy_matches_spec_classification() {
        use RestartPolicy::*;
        assert_eq!(component_restart_policy(ComponentId::Qso), Restartable);
        assert_eq!(
            component_restart_policy(ComponentId::Autonomous),
            Restartable
        );
        assert_eq!(
            component_restart_policy(ComponentId::DxCluster),
            Restartable
        );
        assert_eq!(
            component_restart_policy(ComponentId::PskReporter),
            Restartable
        );
        assert_eq!(
            component_restart_policy(ComponentId::RemoteGateway),
            Restartable
        );
        assert_eq!(component_restart_policy(ComponentId::Dsp), Restartable);
        assert_eq!(
            component_restart_policy(ComponentId::Ft8Decoder),
            Restartable
        );
        assert_eq!(component_restart_policy(ComponentId::Hamlib), Restartable);
        assert_eq!(
            component_restart_policy(ComponentId::StationAgent),
            Restartable
        );
        assert_eq!(component_restart_policy(ComponentId::Audio), DegradeOnly);
        assert_eq!(component_restart_policy(ComponentId::Tui), DegradeOnly);
        assert_eq!(component_restart_policy(ComponentId::Config), DegradeOnly);
        assert_eq!(
            component_restart_policy(ComponentId::Coordinator),
            DegradeOnly
        );
        assert_eq!(
            component_restart_policy(ComponentId::Ft8Transmitter),
            Restartable
        );
        assert_eq!(component_restart_policy(ComponentId::WsjtxUdp), DegradeOnly);
        assert_eq!(
            component_restart_policy(ComponentId::WsjtxDecodeListener),
            DegradeOnly
        );
        assert_eq!(
            component_restart_policy(ComponentId::PskReporterHeardBy),
            DegradeOnly
        );
        assert_eq!(
            component_restart_policy(ComponentId::LotwActivity),
            DegradeOnly
        );
    }

    #[test]
    fn qso_drop_scope_matches_pan5_classification() {
        use QsoDropScope::*;
        assert_eq!(qso_drop_for(ComponentId::Qso).map(|v| v.0), Some(All));
        assert_eq!(qso_drop_for(ComponentId::Hamlib).map(|v| v.0), Some(All));
        assert_eq!(qso_drop_for(ComponentId::Audio).map(|v| v.0), Some(All));
        assert_eq!(
            qso_drop_for(ComponentId::StationAgent).map(|v| v.0),
            Some(RemoteOnly)
        );
        for id in [
            ComponentId::Dsp,
            ComponentId::Ft8Decoder,
            ComponentId::Ft8Transmitter,
            ComponentId::Tui,
            ComponentId::Config,
            ComponentId::Coordinator,
            ComponentId::DxCluster,
            ComponentId::PskReporter,
            ComponentId::RemoteGateway,
            ComponentId::Autonomous,
            ComponentId::WsjtxUdp,
            ComponentId::WsjtxDecodeListener,
            ComponentId::PskReporterHeardBy,
            ComponentId::LotwActivity,
        ] {
            assert!(qso_drop_for(id).is_none(), "{id}");
        }
    }

    #[test]
    fn degradation_message_names_every_supervised_component() {
        for id in [
            ComponentId::Autonomous,
            ComponentId::DxCluster,
            ComponentId::PskReporter,
            ComponentId::RemoteGateway,
            ComponentId::Qso,
            ComponentId::Hamlib,
            ComponentId::StationAgent,
            ComponentId::Audio,
            ComponentId::WsjtxDecodeListener,
            ComponentId::PskReporterHeardBy,
            ComponentId::LotwActivity,
        ] {
            assert_ne!(degradation_message(id), "Component failed", "{id}");
        }
    }
}

/// PAN-147: shared test-only guard for audit-log temp paths.
///
/// The three former per-module `audit_tmp()` helpers (two in `tx.rs`, one in
/// `station_agent/mod.rs`) handed out `(pid, counter)`-keyed paths and never
/// deleted the files. `pancetta_agent::audit::AuditLog` opens its file in
/// append mode on every write, so a leftover file at a path a later
/// PID-reusing process regenerates corrupts that test's read-back (the
/// PAN-147 incident: a 2-line read where 1 was written). This guard models
/// the proven `TempPath` helper in `pancetta-agent/src/audit.rs`'s own test
/// module (private to that crate, hence this replication): it deletes any
/// stale occupant of the path — and its rotation-archive siblings — before
/// handing it out, and deletes them again on drop.
#[cfg(test)]
pub(crate) mod audit_test_util {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    // Deterministic unique suffix for temp files — NOT a clock, NOT random.
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// A temp-file path (and its rotation archives) with cleanup before
    /// first use and on drop.
    pub(crate) struct TempPath(PathBuf);

    impl TempPath {
        /// A fresh `{prefix}-{pid}-{n}.log` path under `std::env::temp_dir()`,
        /// pre-cleaned so a PID-reusing earlier run's leftover cannot collide.
        pub(crate) fn new(prefix: &str) -> Self {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("{prefix}-{}-{n}.log", std::process::id()));
            let tp = Self(path);
            // Ensure a clean slate if a prior run left files behind.
            tp.cleanup();
            tp
        }

        /// Guard an explicit path (same pre-clean). Used by this module's own
        /// tests; available for deterministic fixtures elsewhere.
        pub(crate) fn at(path: PathBuf) -> Self {
            let tp = Self(path);
            tp.cleanup();
            tp
        }

        pub(crate) fn path(&self) -> PathBuf {
            self.0.clone()
        }

        fn slot(&self, n: usize) -> PathBuf {
            if n == 0 {
                return self.0.clone();
            }
            let mut s = self.0.clone().into_os_string();
            s.push(format!(".{n}"));
            PathBuf::from(s)
        }

        fn cleanup(&self) {
            // 4 = ARCHIVE_COUNT + 1 margin, hardcoded because
            // `pancetta_agent::audit::ARCHIVE_COUNT` is private to that crate.
            for n in 0..=4 {
                let p = self.slot(n);
                let _ = std::fs::remove_file(&p);
                let _ = std::fs::remove_dir_all(&p);
            }
        }
    }

    impl Drop for TempPath {
        fn drop(&mut self) {
            self.cleanup();
        }
    }

    mod tests {
        use super::*;

        /// PAN-147 regression: a stale file left at the exact path a later
        /// PID-reusing run regenerates used to precede that run's append-mode
        /// writes, inflating the read-back (2 lines instead of 1). The guard
        /// must sweep the stale file and its `.1`..`.4` rotation siblings
        /// before use, and everything again on drop.
        #[test]
        fn stale_leftover_file_and_archive_are_swept_before_use() {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!(
                "pancetta-audit-util-test-{}-{n}.log",
                std::process::id()
            ));
            let siblings: Vec<PathBuf> = (1..=4)
                .map(|slot| p.with_extension(format!("log.{slot}")))
                .collect();
            std::fs::write(&p, "stale line\n").unwrap();
            for s in &siblings {
                std::fs::write(s, "stale archive\n").unwrap();
            }

            let t = TempPath::at(p.clone());
            assert!(!p.exists(), "stale base file must be gone before use");
            for s in &siblings {
                assert!(!s.exists(), "stale archive sibling {s:?} must be gone");
            }

            let audit = pancetta_agent::audit::AuditLog::new(p.clone());
            audit
                .append(&pancetta_agent::audit::AuditEvent {
                    ts_unix_ms: 0,
                    kind: pancetta_agent::audit::AuditKind::TxDenied,
                    operator_callsign: None,
                    detail: "one fresh line".into(),
                })
                .expect("append must record");
            let lines = std::fs::read_to_string(&p).unwrap().lines().count();
            assert_eq!(
                lines, 1,
                "exactly this run's record — stale bytes must not precede it"
            );

            drop(t);
            assert!(!p.exists(), "drop must delete the base file");
            for s in &siblings {
                assert!(!s.exists(), "drop must delete archive sibling {s:?}");
            }
        }

        #[test]
        fn new_names_carry_prefix_pid_and_unique_counter() {
            let a = TempPath::new("pancetta-audit-util-naming");
            let path = a.path();
            assert!(path.starts_with(std::env::temp_dir()));
            let name = path
                .file_name()
                .expect("path has a file name")
                .to_string_lossy()
                .into_owned();
            assert!(name.contains("pancetta-audit-util-naming"), "{name}");
            assert!(
                name.contains(&std::process::id().to_string()),
                "{name} must carry the pid"
            );
            let b = TempPath::new("pancetta-audit-util-naming");
            assert_ne!(a.path(), b.path(), "counter must keep paths distinct");
        }
    }
}

mod contest;

#[cfg(feature = "test-harness")]
#[doc(hidden)]
#[path = "tx/test_harness.rs"]
pub mod testing;

#[cfg(test)]
mod active_qso_freq_tests {
    use super::ActiveQsoFreq;

    #[test]
    fn active_qso_freq_secondary_expires_without_write() {
        let expires_at = pancetta_core::time::UtcTimestamp::now();
        let hint = ActiveQsoFreq {
            primary_hz: 1900.0,
            secondary: Some((1500.0, expires_at)),
        };
        assert_eq!(
            hint.live_secondary_hz(expires_at - jiff::SignedDuration::from_nanos(1)),
            Some(1500.0)
        );
        assert_eq!(hint.live_secondary_hz(expires_at), None);
        assert_eq!(
            hint.live_secondary_hz(expires_at + jiff::SignedDuration::from_nanos(1)),
            None
        );
        assert_eq!(hint.primary_hz, 1900.0);
        assert_eq!(hint.secondary, Some((1500.0, expires_at)));
    }
}

#[cfg(test)]
#[path = "tests/waterfall_session_restore_tests.rs"]
mod waterfall_session_restore_tests;

#[cfg(test)]
#[path = "tests/slot_clock_consumers_tests.rs"]
mod slot_clock_consumers_tests;

#[cfg(test)]
#[path = "tests/tui_slot_timing_tests.rs"]
mod tui_slot_timing_tests;

#[cfg(test)]
#[path = "tests/rig_control_off_mute_tests.rs"]
mod rig_control_off_mute_tests;

#[cfg(test)]
#[path = "tests/vox_shutdown_ptt_off_tests.rs"]
mod vox_shutdown_ptt_off_tests;

#[cfg(test)]
#[path = "tests/data_dir_tests.rs"]
mod data_dir_tests;

#[cfg(test)]
#[path = "tests/cqdx_spot_feed_tests.rs"]
mod cqdx_spot_feed_tests;
