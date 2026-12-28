//! Pure bus→protocol translation functions.
//!
//! All functions are stateless and synchronous — no I/O, no async — so they
//! are trivially unit-testable without a running coordinator.
//!
//! `DecodedMessage` frames are intentionally NOT handled by
//! [`server_event_from_bus`]: decoded frames require caller-supplied context
//! (dial frequency, station lookup flags, our callsign) that the bus message
//! alone does not carry. The component calls [`decoded_to_view`] directly with
//! that enriched context and emits `ServerEvent::decoded(view)` itself.

use pancetta_core::time::UtcTimestamp;
use pancetta_ft8::DecodedMessage;
use pancetta_protocol::{
    DecodedView, PendingCall, Placement, PlacementSlice, QsoProgress, ServerEvent, Spectrum,
};

use crate::message_bus::{
    ActiveQsoSnapshotItem, MessageType, PendingCallSnapshotItem, RigControlMessage,
};

/// Convert a single active-QSO snapshot item into the wire `QsoProgress` type.
///
/// Field names match between `ActiveQsoSnapshotItem` and `QsoProgress` so this
/// is a direct copy; Strings are cloned, Copy types are copied.
pub(crate) fn qso_item_to_progress(item: &ActiveQsoSnapshotItem) -> QsoProgress {
    QsoProgress {
        qso_id: item.qso_id.clone(),
        their_callsign: item.their_callsign.clone(),
        state: item.state.clone(),
        frequency_hz: item.frequency_hz,
        tx_parity: item.tx_parity,
        ladder_labels: item.ladder_labels.clone(),
        ladder_ours: item.ladder_ours.clone(),
        ladder_index: item.ladder_index,
        now_line: item.now_line.clone(),
        next_line: item.next_line.clone(),
        last_tx_text: item.last_tx_text.clone(),
        last_rx_text: item.last_rx_text.clone(),
        report_sent: item.report_sent,
        report_received: item.report_received,
        dx_last_activity: item.dx_last_activity.clone(),
        started_at: item.started_at,
    }
}

/// Convert a pending cross-parity call queue item into the wire `PendingCall` type.
pub(crate) fn pending_item_to_call(item: &PendingCallSnapshotItem) -> PendingCall {
    PendingCall {
        callsign: item.callsign.clone(),
        dx_parity: item.dx_parity,
        waited_secs: item.waited_secs,
    }
}

/// Return `true` when `to` (the `to_callsign` field of a decoded frame) is
/// addressed to `our_callsign`.
///
/// PAN-330: delegates to the shared core predicate
/// (`pancetta_core::callsign::decode_directed_at_us`) — the same one the
/// TUI relay uses — so prefix-portable destinations (`EA8/K5ARH` directed
/// at `K5ARH`), mixed case and resolved hash renders match, while `None`,
/// empty/whitespace-only and unresolved-hash (`<...>`) destinations do not.
pub(crate) fn directed_at_us(to: Option<&str>, our_callsign: &str) -> bool {
    pancetta_core::callsign::decode_directed_at_us(to, our_callsign)
}

/// Convert a decoded FT8 frame into the wire `DecodedView` type.
///
/// The caller supplies the enriched context that the bus message alone does
/// not carry:
/// - `dial_hz`: the rig's current RX dial frequency in Hz (absolute RF =
///   `dial_hz + msg.frequency_offset`).
/// - `our_callsign`: used to detect frames addressed to us.
/// - `worked_before`, `needed`, `atno`: from the shared station-lookup cache.
///
/// `priority_score` is `None` — deferred to a later sub-plan; the scorer is
/// kept out of this pure translation layer.
pub(crate) fn decoded_to_view(
    msg: &DecodedMessage,
    dial_hz: f64,
    our_callsign: &str,
    worked_before: bool,
    needed: bool,
    atno: bool,
) -> DecodedView {
    DecodedView {
        timestamp: UtcTimestamp::try_from(msg.timestamp)
            .expect("system time is within jiff's range"),
        frequency_hz: dial_hz + msg.frequency_offset,
        snr: msg.snr_db.round() as i32,
        delta_time: msg.time_offset as f32,
        delta_freq: msg.frequency_offset as f32,
        call_sign: msg.message.from_callsign.clone(),
        grid_square: msg.message.grid_square.clone(),
        message: msg.text.clone(),
        slot_parity: msg.slot_parity,
        is_directed_at_us: directed_at_us(msg.message.to_callsign.as_deref(), our_callsign),
        worked_before,
        needed,
        atno,
        priority_score: None,
    }
}

/// Bin pair-averaging factor applied when downsampling a native-resolution
/// waterfall row into the wire `spectrum` event. Takes the decoder's native
/// ~2.93 Hz/bin resolution down to ~5.86 Hz/bin, matching panino's originally
/// proposed fixture default (dispensa Q-0024) with the least client-side
/// rework — the concurred answer left the exact bin count as "sender's
/// choice, no strong preference."
const SPECTRUM_DOWNSAMPLE: usize = 2;

/// Convert one native-resolution waterfall row into the wire `spectrum`
/// server event (dispensa Q-0024).
///
/// - Pair-averages adjacent bins down by [`SPECTRUM_DOWNSAMPLE`] (simple
///   mean of the dB values — a display-only decimation, not a power-domain
///   average; accuracy beyond "looks right on a waterfall" isn't needed
///   here).
/// - Converts `audio_bin_start_hz` (baseband, 0–3000 Hz FT8 passband) to
///   RF-absolute by adding `dial_hz`, mirroring [`decoded_to_view`]'s
///   frequency enrichment.
/// - `seq` and `timestamp` are caller-assigned; this function only shapes
///   the payload.
pub(crate) fn spectrum_row_to_event(
    audio_bin_start_hz: f64,
    bin_width_hz: f64,
    mags_db: &[f32],
    timestamp: UtcTimestamp,
    dial_hz: f64,
    seq: u64,
) -> ServerEvent {
    let downsampled: Vec<f32> = mags_db
        .chunks(SPECTRUM_DOWNSAMPLE)
        .map(|chunk| chunk.iter().sum::<f32>() / chunk.len() as f32)
        .collect();

    ServerEvent::Spectrum {
        spectrum: Spectrum {
            bin_start_hz: dial_hz + audio_bin_start_hz,
            bin_width_hz: bin_width_hz * SPECTRUM_DOWNSAMPLE as f64,
            mags_db: downsampled,
            seq,
            timestamp,
        },
    }
}

/// Convert the qso-crate `PlacementSnapshot` into the wire `placement`
/// server event (dispensa Q-0026). Field-for-field copy, dropping
/// `clear_both_slots`/`noise_floor` (local-TUI-only, not part of the agreed
/// wire contract) — same allocator-sourced data `coordinator/tui_relay.rs`
/// converts for the local `PlacementView`, so remote and local clients see
/// identical rankings (single-scorer invariant).
pub(crate) fn placement_snapshot_to_event(
    snapshot: &pancetta_qso::frequency::PlacementSnapshot,
) -> ServerEvent {
    ServerEvent::Placement {
        placement: Placement {
            slices: snapshot
                .slices
                .iter()
                .map(|c| PlacementSlice {
                    offset_hz: c.offset_hz,
                    score: c.score,
                    clear_first: c.clear_first,
                    clear_second: c.clear_second,
                })
                .collect(),
            openness: snapshot.openness.clone(),
            bin_hz: snapshot.bin_hz,
            range: snapshot.range,
        },
    }
}

/// Map enrichment-free `MessageType` variants to `ServerEvent`.
///
/// Returns `None` for every variant that either requires caller-supplied
/// context (e.g. `DecodedMessage` — handled via [`decoded_to_view`]) or is
/// not relevant to remote clients.
pub(crate) fn server_event_from_bus(msg: &MessageType) -> Option<ServerEvent> {
    match msg {
        MessageType::QsoEnded {
            qso_id,
            their_callsign,
            outcome,
            reason,
            at,
        } => Some(ServerEvent::QsoEnded {
            qso_id: qso_id.clone(),
            their_callsign: their_callsign.clone(),
            outcome: *outcome,
            reason: reason.clone(),
            at: *at,
        }),
        MessageType::QsoUploadState {
            qso_id,
            destination,
            state,
            remote_id,
            at,
        } => Some(ServerEvent::QsoLogged {
            qso_id: qso_id.clone(),
            // PAN-570: a destination outside the frame's fixed list (Wavelog)
            // yields no frame.
            destination: super::super::qso_logged::wire_destination(*destination)?.to_string(),
            state: *state,
            remote_id: remote_id.clone(),
            at: *at,
        }),
        MessageType::ActiveQsosSnapshot { qsos, pending } => Some(ServerEvent::ActiveQsos {
            qsos: qsos.iter().map(qso_item_to_progress).collect(),
            pending: pending.iter().map(pending_item_to_call).collect(),
        }),
        MessageType::RigControl(RigControlMessage::FrequencyResponse { vfo, frequency }) => {
            Some(ServerEvent::Frequency {
                vfo: *vfo,
                frequency_hz: *frequency,
            })
        }
        MessageType::RigControl(RigControlMessage::SignalStrengthResponse { db_over_s9 }) => {
            Some(ServerEvent::SignalStrength {
                db_over_s9: *db_over_s9,
            })
        }
        MessageType::SplitStatus { tx_hz } => Some(ServerEvent::Split { tx_hz: *tx_hz }),
        MessageType::TxStatus { active } => Some(ServerEvent::TxStatus { active: *active }),
        MessageType::ModeStatus { mode } => Some(ServerEvent::Mode { mode: mode.clone() }),
        // PAN-341: the bus policy echo (TUI banner + remote observation)
        // becomes the existing wire `txPolicy` event — no new wire shape.
        MessageType::TxPolicyStatus { policy } => Some(ServerEvent::TxPolicy { policy: *policy }),
        MessageType::TxPlacementUpdate { snapshot } => Some(placement_snapshot_to_event(snapshot)),
        MessageType::TxDenied { reason, .. } => Some(ServerEvent::Error {
            component: "tx".to_string(),
            message: format!("remote TX denied: {reason}"),
        }),
        _ => None,
    }
}

#[cfg(test)]
// rationale: test-only builder structs assigned field-by-field after default();
// sequential assignment reads clearer than a struct-update splat.
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use pancetta_core::slot::SlotParity;
    use pancetta_core::time::UtcTimestamp;
    use pancetta_ft8::{DecodedMessage, Ft8Message};

    #[test]
    fn qso_upload_state_translates_to_qso_logged() {
        let at = UtcTimestamp::now();
        let msg = MessageType::QsoUploadState {
            qso_id: "qso-1".into(),
            destination: pancetta_dx::upload_outbox::UploadDestination::Cqdx,
            state: pancetta_protocol::QsoLoggedState::Uploaded,
            remote_id: Some("remote-1".into()),
            at,
        };
        assert_eq!(
            server_event_from_bus(&msg),
            Some(ServerEvent::QsoLogged {
                qso_id: "qso-1".into(),
                destination: "cqdx".into(),
                state: pancetta_protocol::QsoLoggedState::Uploaded,
                remote_id: Some("remote-1".into()),
                at,
            })
        );
    }

    #[test]
    fn qso_ended_translates_to_server_event() {
        let at = UtcTimestamp::now();
        let msg = MessageType::QsoEnded {
            qso_id: "q1".into(),
            their_callsign: "K1ABC".into(),
            outcome: pancetta_protocol::QsoEndedOutcome::Failed,
            reason: Some("ProtocolError".into()),
            at,
        };
        assert_eq!(
            server_event_from_bus(&msg),
            Some(ServerEvent::QsoEnded {
                qso_id: "q1".into(),
                their_callsign: "K1ABC".into(),
                outcome: pancetta_protocol::QsoEndedOutcome::Failed,
                reason: Some("ProtocolError".into()),
                at
            })
        );
    }

    // ── directed_at_us ───────────────────────────────────────────────────────

    #[test]
    fn directed_at_us_exact_match() {
        assert!(directed_at_us(Some("K5ARH"), "K5ARH"));
    }

    #[test]
    fn directed_at_us_suffix_on_to() {
        assert!(directed_at_us(Some("K5ARH/P"), "K5ARH"));
    }

    #[test]
    fn directed_at_us_suffix_on_ours() {
        assert!(directed_at_us(Some("K5ARH"), "K5ARH/M"));
    }

    #[test]
    fn directed_at_us_different_call() {
        assert!(!directed_at_us(Some("W1XYZ"), "K5ARH"));
    }

    #[test]
    fn directed_at_us_none() {
        assert!(!directed_at_us(None, "K5ARH"));
    }

    #[test]
    fn directed_at_us_empty_string() {
        assert!(!directed_at_us(Some(""), "K5ARH"));
    }

    // ── qso_item_to_progress ─────────────────────────────────────────────────

    fn make_snapshot_item() -> ActiveQsoSnapshotItem {
        ActiveQsoSnapshotItem {
            qso_id: "qso-001".into(),
            their_callsign: "ZL3IO".into(),
            state: "WaitingForReport".into(),
            frequency_hz: 1500.0,
            tx_parity: Some(SlotParity::Odd),
            ladder_labels: vec!["Grid".into(), "Rpt".into()],
            ladder_ours: vec![true, false],
            ladder_index: 1,
            now_line: "TX: ZL3IO K5ARH R-09".into(),
            next_line: "RR73".into(),
            last_tx_text: Some("ZL3IO K5ARH R-09".into()),
            last_tx_at: None,
            last_rx_text: Some("K5ARH ZL3IO -12".into()),
            last_rx_at: None,
            snr_rx: Some(-12),
            report_sent: Some(-9),
            report_received: Some(-12),
            exchange_count: 3,
            initiated_by: "Manual".into(),
            call_count: 2,
            max_calls: 25,
            watchdog_deadline: None,
            dx_last_activity: Some("\u{2192} us -12".into()),
            started_at: UtcTimestamp::now(),
            hound: false,
            pending_freq_drift_hz: None,
            pending_freq_drift_since: None,
        }
    }

    #[test]
    fn qso_item_to_progress_copies_key_fields() {
        let item = make_snapshot_item();
        let prog = qso_item_to_progress(&item);

        assert_eq!(prog.qso_id, "qso-001");
        assert_eq!(prog.their_callsign, "ZL3IO");
        assert_eq!(prog.state, "WaitingForReport");
        assert_eq!(prog.frequency_hz, 1500.0);
        assert_eq!(prog.tx_parity, Some(SlotParity::Odd));
        assert_eq!(prog.ladder_index, 1);
        assert_eq!(prog.report_sent, Some(-9));
        assert_eq!(prog.dx_last_activity, Some("\u{2192} us -12".into()));
        assert_eq!(prog.started_at, item.started_at);
    }

    // ── pending_item_to_call ──────────────────────────────────────────────────

    #[test]
    fn pending_item_to_call_copies_all_fields() {
        let item = PendingCallSnapshotItem {
            callsign: "VK9XX".into(),
            dx_parity: Some(SlotParity::Even),
            waited_secs: 45,
        };
        let call = pending_item_to_call(&item);
        assert_eq!(call.callsign, "VK9XX");
        assert_eq!(call.dx_parity, Some(SlotParity::Even));
        assert_eq!(call.waited_secs, 45);
    }

    // ── decoded_to_view ───────────────────────────────────────────────────────

    /// PAN-330 AC1: the gateway's `decoded_to_view` marks prefix/suffix
    /// portable, mixed-case and resolved-hash destinations directed at us,
    /// and does not mark absent, empty, whitespace-only, unresolved-hash or
    /// wrong-call destinations.
    #[test]
    fn directed_decode_table() {
        let view = |to: Option<&str>| {
            let mut ft8_msg = Ft8Message::default();
            ft8_msg.from_callsign = Some("DL1ABC".into());
            ft8_msg.to_callsign = to.map(str::to_string);
            let mut msg = DecodedMessage::new(ft8_msg, -10.0, 0.0, 1000.0, 0.0);
            msg.text = match to {
                Some(t) => format!("{t} DL1ABC -10"),
                None => "DL1ABC -10".into(),
            };
            decoded_to_view(&msg, 14_074_000.0, "K5ARH", false, false, false)
        };
        // The ticket's headline: `EA8/K5ARH DL1ABC -10` is directed at us.
        assert!(view(Some("EA8/K5ARH")).is_directed_at_us);
        assert!(view(Some("K5ARH/P")).is_directed_at_us);
        assert!(view(Some("k5arh")).is_directed_at_us);
        assert!(view(Some("<K5ARH>")).is_directed_at_us); // resolved hash render
        assert!(view(Some("K5ARH")).is_directed_at_us); // plain reply to our CQ
                                                        // Not directed at us.
        assert!(!view(Some("EA8/K5ARG")).is_directed_at_us);
        assert!(!view(Some("DL1ABC")).is_directed_at_us);
        assert!(!view(Some("<...>")).is_directed_at_us); // unresolved hash
        assert!(!view(None).is_directed_at_us);
        assert!(!view(Some("")).is_directed_at_us);
        assert!(!view(Some("   ")).is_directed_at_us);
    }

    #[test]
    fn decoded_to_view_fields() {
        let mut ft8_msg = Ft8Message::default();
        ft8_msg.from_callsign = Some("D2UY".into());
        ft8_msg.to_callsign = Some("K5ARH".into());
        ft8_msg.grid_square = Some("JI64".into());

        let mut msg = DecodedMessage::new(ft8_msg, -9.4, 1.0, 1500.0, 0.3);
        // Override text so it reflects the message we injected.
        msg.text = "K5ARH D2UY -09".into();
        msg.slot_parity = Some(SlotParity::Even);

        let view = decoded_to_view(&msg, 14_074_000.0, "K5ARH", true, false, true);

        assert_eq!(view.frequency_hz, 14_074_000.0 + 1500.0);
        assert_eq!(view.snr, -9);
        assert_eq!(view.delta_freq, 1500.0_f32);
        assert_eq!(view.delta_time, 0.3_f32);
        assert_eq!(view.call_sign, Some("D2UY".into()));
        assert_eq!(view.grid_square, Some("JI64".into()));
        assert_eq!(view.message, "K5ARH D2UY -09");
        assert_eq!(view.slot_parity, Some(SlotParity::Even));
        assert!(view.is_directed_at_us);
        assert!(view.worked_before);
        assert!(!view.needed);
        assert!(view.atno);
        assert!(view.priority_score.is_none());
    }

    // ── server_event_from_bus ─────────────────────────────────────────────────

    #[test]
    fn active_qsos_snapshot_maps_to_active_qsos_event() {
        let msg = MessageType::ActiveQsosSnapshot {
            qsos: vec![make_snapshot_item()],
            pending: vec![],
        };
        match server_event_from_bus(&msg) {
            Some(ServerEvent::ActiveQsos { qsos, pending }) => {
                assert_eq!(qsos.len(), 1);
                assert_eq!(pending.len(), 0);
            }
            other => panic!("expected ActiveQsos, got {:?}", other),
        }
    }

    #[test]
    fn frequency_response_maps_to_frequency_event() {
        let msg = MessageType::RigControl(RigControlMessage::FrequencyResponse {
            vfo: 0,
            frequency: 14_074_000,
        });
        match server_event_from_bus(&msg) {
            Some(ServerEvent::Frequency { vfo, frequency_hz }) => {
                assert_eq!(vfo, 0);
                assert_eq!(frequency_hz, 14_074_000);
            }
            other => panic!("expected Frequency, got {:?}", other),
        }
    }

    #[test]
    fn tx_status_maps_to_tx_status_event() {
        let msg = MessageType::TxStatus { active: true };
        match server_event_from_bus(&msg) {
            Some(ServerEvent::TxStatus { active }) => assert!(active),
            other => panic!("expected TxStatus, got {:?}", other),
        }
    }

    #[test]
    fn mode_status_maps_to_mode_event() {
        let msg = MessageType::ModeStatus {
            mode: "FT4".to_string(),
        };
        match server_event_from_bus(&msg) {
            Some(ServerEvent::Mode { mode }) => assert_eq!(mode, "FT4"),
            other => panic!("expected Mode, got {:?}", other),
        }
    }

    /// PAN-341: every `TxPolicyStatus` bus message maps to the existing wire
    /// `txPolicy` event, policy carried unchanged (the wire values themselves
    /// are pinned by pancetta-protocol's `event_roundtrips` /
    /// `respond_only_policy_wire_value` / `tx_policy_wire_casing`).
    #[test]
    fn tx_policy_status_maps_to_tx_policy_event() {
        use pancetta_core::TxPolicy;
        for policy in [TxPolicy::Full, TxPolicy::RespondOnly, TxPolicy::Disabled] {
            let msg = MessageType::TxPolicyStatus { policy };
            match server_event_from_bus(&msg) {
                Some(ServerEvent::TxPolicy { policy: p }) => assert_eq!(p, policy),
                other => panic!("expected TxPolicy({policy:?}), got {other:?}"),
            }
        }
    }

    // ── spectrum_row_to_event ────────────────────────────────────────────────

    #[test]
    fn spectrum_row_downsamples_and_converts_to_rf_absolute() {
        let mags: Vec<f32> = vec![-100.0, -90.0, -80.0, -70.0];
        let ts = UtcTimestamp::now();
        let event = spectrum_row_to_event(0.0, 2.9296875, &mags, ts, 14_074_000.0, 7);

        match event {
            ServerEvent::Spectrum { spectrum } => {
                assert_eq!(spectrum.bin_start_hz, 14_074_000.0);
                assert!((spectrum.bin_width_hz - 5.859375).abs() < 1e-9);
                assert_eq!(spectrum.mags_db, vec![-95.0, -75.0]);
                assert_eq!(spectrum.seq, 7);
                assert_eq!(spectrum.timestamp, ts);
            }
            other => panic!("expected Spectrum, got {:?}", other),
        }
    }

    #[test]
    fn spectrum_row_handles_odd_bin_count() {
        let mags: Vec<f32> = vec![-100.0, -90.0, -80.0];
        let event = spectrum_row_to_event(0.0, 2.93, &mags, UtcTimestamp::now(), 14_074_000.0, 0);

        match event {
            ServerEvent::Spectrum { spectrum } => {
                // Last unpaired bin averages with itself.
                assert_eq!(spectrum.mags_db, vec![-95.0, -80.0]);
            }
            other => panic!("expected Spectrum, got {:?}", other),
        }
    }

    #[test]
    fn spectrum_row_adds_dial_to_nonzero_audio_offset() {
        let event =
            spectrum_row_to_event(1500.0, 2.93, &[-100.0], UtcTimestamp::now(), 7_074_000.0, 0);
        match event {
            ServerEvent::Spectrum { spectrum } => {
                assert_eq!(spectrum.bin_start_hz, 7_074_000.0 + 1500.0);
            }
            other => panic!("expected Spectrum, got {:?}", other),
        }
    }

    #[test]
    fn decoded_message_returns_none() {
        let msg = MessageType::DecodedMessage(DecodedMessage::new(
            Ft8Message::default(),
            0.0,
            1.0,
            0.0,
            0.0,
        ));
        assert!(server_event_from_bus(&msg).is_none());
    }

    // ── placement_snapshot_to_event ──────────────────────────────────────────

    #[test]
    fn placement_snapshot_to_event_maps_fields_and_drops_local_only_fields() {
        use pancetta_qso::frequency::{FrequencyCandidate, PlacementSnapshot};

        let snapshot = PlacementSnapshot {
            slices: vec![FrequencyCandidate {
                offset_hz: 1500.0,
                score: 42.5,
                clear_both_slots: true,
                clear_first: true,
                clear_second: true,
                noise_floor: -120.0,
            }],
            openness: vec![3, 2, 0],
            bin_hz: 5.86,
            range: (200.0, 3000.0),
        };

        let event = placement_snapshot_to_event(&snapshot);
        match event {
            ServerEvent::Placement { placement } => {
                assert_eq!(placement.slices.len(), 1);
                assert_eq!(placement.slices[0].offset_hz, 1500.0);
                assert_eq!(placement.slices[0].score, 42.5);
                assert!(placement.slices[0].clear_first);
                assert!(placement.slices[0].clear_second);
                assert_eq!(placement.openness, vec![3, 2, 0]);
                assert_eq!(placement.bin_hz, 5.86);
                assert_eq!(placement.range, (200.0, 3000.0));
            }
            other => panic!("expected Placement, got {other:?}"),
        }
    }

    /// PAN-291: TX meter readings and capability stay local until dispensa
    /// Q-0081 defines the `txMeter` event.
    #[test]
    fn tx_meter_messages_are_not_on_the_wire() {
        use crate::message_bus::RigControlMessage;
        use pancetta_core::tx_meter::{ForwardPower, TxMeterCapability, TxMeterReading};

        let reading = MessageType::RigControl(RigControlMessage::TxMeterResponse(TxMeterReading {
            forward_power: Some(ForwardPower::Watts(48.0)),
            alc: Some(0.8),
        }));
        assert!(server_event_from_bus(&reading).is_none());
        let capability =
            MessageType::RigControl(RigControlMessage::TxMeterCapability(TxMeterCapability {
                forward_power: true,
                alc: true,
                alc_limit: Some(0.5),
            }));
        assert!(server_event_from_bus(&capability).is_none());
    }

    #[test]
    fn server_event_from_bus_handles_tx_placement_update() {
        use pancetta_qso::frequency::PlacementSnapshot;

        let snapshot = PlacementSnapshot {
            slices: vec![],
            openness: vec![],
            bin_hz: 5.86,
            range: (200.0, 3000.0),
        };
        let msg = MessageType::TxPlacementUpdate { snapshot };
        let event = server_event_from_bus(&msg);
        assert!(
            matches!(event, Some(ServerEvent::Placement { .. })),
            "expected Some(Placement), got {event:?}"
        );
    }

    /// dispensa Q-0051 Phase C: a remote-TX arm-gate drop must reach
    /// connected clients as the existing generic `error` event — no new wire
    /// shape, reusing `ServerEvent::Error { component, message }`.
    #[test]
    fn server_event_from_bus_maps_tx_denied_to_the_generic_error_event() {
        let msg = MessageType::TxDenied {
            reason: "not armed/permitted".to_string(),
            qso_id: Some("qso-9".to_string()),
        };
        let event = server_event_from_bus(&msg);
        match event {
            Some(ServerEvent::Error { component, message }) => {
                assert_eq!(component, "tx");
                assert!(
                    message.contains("not armed/permitted"),
                    "message should carry the reason: {message}"
                );
            }
            other => panic!("expected Some(ServerEvent::Error {{ .. }}), got {other:?}"),
        }
    }
}
