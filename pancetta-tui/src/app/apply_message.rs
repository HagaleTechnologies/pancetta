//! PAN-571: the coordinator-message handler, moved verbatim out of
//! `TuiRunner::handle_message` so the full-screen TUI and the plain
//! front end (`crate::plain`) apply every `TuiMessage` to `App` through one
//! function. This file must never write to standard output: the one side
//! effect the runner had here, the `AlertBell` bell, stays in `TuiRunner`.

use pancetta_core::time::UtcTimestamp;

use crate::app::App;
use crate::tui_runner::TuiMessage;

impl App {
    /// Apply one coordinator message to the App state. Pure state update:
    /// `TuiMessage::AlertBell` is a no-op here (the TUI runner rings the
    /// bell itself; the plain front end prints `alert`).
    pub async fn apply_message(&mut self, message: TuiMessage) {
        let app = self;

        match message {
            TuiMessage::DecodedMessage(decoded) => {
                let _ = app.add_decoded_message(decoded).await;
            }
            TuiMessage::FrequencyUpdate { vfo: _, frequency } => {
                app.update_frequency(frequency);
            }
            TuiMessage::SignalStrengthUpdate { db_over_s9 } => {
                app.update_signal_strength(db_over_s9);
            }
            TuiMessage::SwrUpdate { swr } => {
                app.update_swr(swr);
            }
            TuiMessage::TxMeterUpdate(reading) => {
                app.update_tx_meter(reading);
            }
            TuiMessage::TxMeterCapability(capability) => {
                app.set_tx_meter_capability(capability);
                if !capability.alc {
                    app.tx_drive_available = false;
                }
            }
            TuiMessage::TxDriveState {
                db,
                ceiling_db,
                mode,
                available,
            } => {
                app.tx_drive = Some((db, ceiling_db));
                app.tx_drive_mode = Some(mode);
                app.tx_drive_available = available
                    && app
                        .tx_meter_capability
                        .is_none_or(|capability| capability.alc);
            }
            TuiMessage::DxSpot {
                callsign,
                frequency,
                mode,
                band,
                spotter: _,
                worked_before,
                needed,
                atno,
                band_needed,
            } => {
                // PAN-345: the cluster's parsed mode, `Unknown` when the
                // comment named none; the band the coordinator derived.
                app.add_dx_spot(
                    callsign,
                    frequency as f64,
                    band,
                    mode.map_or_else(|| "Unknown".to_string(), |m| m.to_string()),
                    0,
                    worked_before,
                    needed,
                    atno,
                    band_needed,
                );
            }
            TuiMessage::Error {
                component: _,
                message,
                code,
            } => {
                app.add_coded_error_message(message, code);
            }
            TuiMessage::ErrorResolved { component, code } => {
                if app.resolve_alerts(code) > 0 {
                    app.set_relay_status(
                        format!("{component} recovered — alert cleared"),
                        pancetta_core::DiagnosticLevel::Info,
                    );
                }
            }
            TuiMessage::QrzLookupUpdate {
                callsign,
                name,
                qth,
                grid,
                country,
                state,
            } => {
                app.qrz_stations.insert(
                    callsign.trim().to_uppercase(),
                    crate::app::QrzStationInfo {
                        name,
                        qth,
                        grid,
                        country,
                        state,
                    },
                );
            }
            TuiMessage::StatusUpdate {
                component,
                status,
                level,
            } => {
                app.update_component_status(component, status, level);
            }
            TuiMessage::CodedStatusUpdate {
                component,
                status,
                level,
                code,
            } => {
                app.update_coded_component_status(component, status, level, code);
            }
            // PAN-287: the coordinator commanded a spot-call QSY; follow it.
            TuiMessage::SpotQsy { dial_hz } => {
                app.apply_spot_qsy(dial_hz);
            }
            TuiMessage::WaterfallUpdate { rows } => {
                app.push_waterfall_rows(rows);
            }
            TuiMessage::SpotGroupUpdate { spots } => {
                app.merge_spot_groups(&spots);
            }
            TuiMessage::AudioLevel { level } => {
                app.audio_level = level;
            }
            TuiMessage::PipelineHealth(health) => {
                app.pipeline_health = Some(health);
                app.prune_acknowledged_readiness();
            }
            TuiMessage::ContestScore(update) => {
                if app
                    .contest_score
                    .as_ref()
                    .is_none_or(|current| update.generation > current.generation)
                {
                    app.contest_score = Some(update);
                }
            }
            TuiMessage::TxSelfParityUpdate(parity) => {
                app.config.station.tx_self_parity = parity;
            }
            TuiMessage::StationReadiness(readiness) => {
                app.station_readiness = Some(readiness);
                app.prune_acknowledged_readiness();
            }
            TuiMessage::ActiveQsosUpdate {
                qsos,
                pending_calls,
            } => {
                app.apply_active_qsos(qsos, pending_calls);
            }
            TuiMessage::QsoHistoryEntry {
                call_sign,
                success,
                completed_at,
                ..
            } => {
                app.push_qso_history(call_sign, success, completed_at);
            }
            TuiMessage::TxFrameLogged {
                text,
                freq_hz,
                timestamp,
                ..
            } => {
                app.add_tx_frame(text, freq_hz, timestamp);
            }
            TuiMessage::AutonomousStatusUpdate(status) => {
                app.update_autonomous_status(status);
            }
            TuiMessage::TxStatus { active } => {
                app.is_transmitting = active;
            }
            TuiMessage::TxQueueUpdate { sending, queued } => {
                app.tx_now_sending = sending;
                app.tx_queued = queued;
            }
            TuiMessage::TxPolicyUpdate { policy } => {
                app.tx_policy = policy;
            }
            TuiMessage::ModeUpdate { mode, dial_seq } => {
                app.station_info.mode = mode;
                app.note_mode_change(dial_seq);
                // A mode switch changes the whole slot/symbol geometry —
                // anything decoded under the old mode is meaningless now.
                // Mirrors the same clear `apply_band_selection` does on a
                // band change.
                app.clear_live_decode_lists();
            }
            TuiMessage::ModeDialConfirmed {
                mode,
                from_hz: _,
                dial_hz,
            } => {
                // Ordered by operator commands, not by the title: a same-band
                // front-panel tune moves only the readback, so the title may
                // differ from the pre-retune dial and still be superseded by
                // nothing. A band key, Shift+F or spot QSY since the switch
                // wins, and the confirmation never changes band.
                let target_hz = (app.station_info.operating_frequency * 1_000_000.0).round() as u64;
                if app.station_info.mode == mode
                    && app.no_dial_command_since_mode_change()
                    && !pancetta_core::types::band::is_band_change(target_hz, dial_hz)
                {
                    app.apply_mode_retune(dial_hz);
                    app.update_frequency(dial_hz);
                }
            }
            TuiMessage::DecodeEffortUpdate { effort, budget_ms } => {
                app.set_decode_effort(effort, budget_ms);
            }
            TuiMessage::SplitUpdate { tx_hz } => {
                app.split_tx_hz = tx_hz;
            }
            TuiMessage::TxOffsetUpdate { offset_hz } => {
                // Whole-branch-review fix: auto-repark (Task 16) writes the
                // shared `tx_offset_hold_hz` atomic with no operator
                // keypress, so this coordinator echo is the ONLY path that
                // updates the TUI's own copy — mirrors what the `o` modal /
                // Enter-park handlers do locally (set the held offset +
                // stamp `parked_since`), plus an explicit
                // `park_coverage_last` reset so the degradation-warning
                // tracker starts a fresh baseline against the NEW
                // frequency instead of comparing against the old one's
                // stale coverage code.
                app.tx_offset_hold_hz = if offset_hz == 0 {
                    None
                } else {
                    Some(offset_hz)
                };
                app.parked_since = if offset_hz == 0 {
                    None
                } else {
                    Some(UtcTimestamp::now())
                };
                app.park_coverage_last = None;
            }
            TuiMessage::FoxModeUpdate { on } => {
                // Authoritative echo from the coordinator — overrides the
                // optimistic Shift+X flip so the FOX chip is always correct.
                app.fox_mode = on;
                // Suggest-never-auto-switch (spec §1): Fox mode benefits from
                // the Run view, but we never change the operator's view for
                // them — just hint that `v` is available.
                if on && app.active_view != crate::view::ActiveView::Run {
                    app.set_relay_status(
                        "FOX on — press v for Run view".to_string(),
                        pancetta_core::DiagnosticLevel::Info,
                    );
                }
            }
            TuiMessage::TxFreqModeUpdate { mode } => {
                // PAN-270: authoritative startup seed from the coordinator's
                // session-restored shared atomic.
                app.tx_freq_mode = mode;
            }
            TuiMessage::DeviceListUpdate {
                input,
                output,
                current_output,
            } => {
                app.set_audio_devices(input, output, current_output);
            }
            TuiMessage::RigConfigUpdate {
                available_ports,
                current_model,
                current_port,
                current_baud_rate,
                current_ptt_method,
                bookmarks,
                select_seq,
            } => {
                app.apply_rig_config_update(
                    available_ports,
                    current_model,
                    current_port,
                    current_baud_rate,
                    current_ptt_method,
                    bookmarks,
                    select_seq,
                );
            }
            TuiMessage::RigBookmarksUpdate { bookmarks } => {
                if app.rig_selection.selected_bookmark_idx >= bookmarks.len() {
                    app.rig_selection.selected_bookmark_idx = bookmarks.len().saturating_sub(1);
                }
                app.rig_selection.bookmarks = bookmarks;
            }
            TuiMessage::RigStatusUpdate { state } => {
                app.rig_connected = state;
            }
            TuiMessage::AudioOutputDefault { is_default } => {
                app.tx_output_default = is_default;
                app.prune_acknowledged_readiness();
            }
            TuiMessage::AudioInputFallback { active } => {
                app.input_fallback = active;
                app.prune_acknowledged_readiness();
            }
            TuiMessage::DiagnosticEvent {
                ts,
                target,
                level,
                text,
                qso_id,
                callsign,
            } => {
                // Task 20d: session QSO counter, counted TUI-side from this
                // same stream (no new bus message) — the coordinator's exact
                // completion text ("QSO with {call} logged (RST …/…)",
                // target "qso", Info) since PR #84.
                if target == "qso"
                    && level == pancetta_core::DiagnosticLevel::Info
                    && text.starts_with("QSO with")
                {
                    app.session_completed += 1;
                }
                if target == "qso"
                    && level == pancetta_core::DiagnosticLevel::Warn
                    && text.starts_with("QSO failed:")
                {
                    app.session_failed += 1;
                }
                if target == "tx.policy" && text.starts_with("dropping stale") {
                    app.session_tx_drops += 1;
                }
                app.push_diagnostic_event(crate::app::DiagnosticEventRecord {
                    ts,
                    target,
                    level,
                    text,
                    qso_id,
                    callsign,
                });
            }
            TuiMessage::RecentQsoOutcome(outcome) => {
                app.push_recent_qso_outcome(outcome);
            }
            TuiMessage::QsoUploadStatuses(statuses) => {
                app.apply_qso_upload_statuses(statuses, UtcTimestamp::now());
            }
            TuiMessage::HeardBy(snapshot) => {
                app.apply_heard_by(snapshot);
            }
            TuiMessage::TxPlacementUpdate { view } => {
                app.apply_placement(view);
            }
            // The terminal bell is the TUI runner's job (it writes BEL to
            // its own standard output); App state has nothing to record for it, and
            // the plain front end prints the word `alert` instead (PAN-571).
            TuiMessage::AlertBell => {}
            TuiMessage::DxWatchlistUpdate { callsigns, pinned } => {
                app.apply_dx_watchlist(&callsigns, &pinned);
            }
            TuiMessage::StationState { callsign, state } => {
                app.set_station_state(&callsign, &state);
            }
            TuiMessage::DxRankRefresh {
                callsign,
                score,
                factors,
                external,
            } => {
                app.refresh_local_rank_from(&callsign, score, factors, external);
            }
        }
    }
}
