//! WSJT-X UDP companion-protocol support (GridTracker/JTAlert interop).
//!
//! See `docs/superpowers/specs/2026-07-13-wsjtx-udp-protocol-notes.md` for the
//! clean-room byte-level protocol reference this module implements against.
//!
//! Lifecycle mirrors `start_pskreporter_component`
//! (`pancetta/src/coordinator/psk_reporter.rs`): `enabled = false` (default)
//! ⇒ no socket is ever bound and a bus-drain task keeps the channel open so
//! the decoder fan-out never backs up; `enabled = true` ⇒ open the socket,
//! emit Heartbeat every 15s and change-driven Status, fan in FT8/FT4 decodes
//! (additive tap in `ft8.rs`) as Decode(2) into a 500-entry retention ring,
//! emit Clear(3) on band change, answer Replay(7) by re-emitting the ring
//! with `New=false`, and emit Close(6) on shutdown. `--replay` forces the
//! drain-only shape regardless of config (see
//! [`super::ApplicationCoordinator::replay_mode`]).
//!
//! PAN-381: [`ingest`] is a separate, receive-only loopback decode listener
//! (`accept_decodes`, independent of `enabled`) that shows a same-host
//! WSJT-X's live Decode(2) datagrams in the TUI, display and scoring only.

pub mod codec;
pub(crate) mod ingest;

use jiff::civil;
use jiff::SignedDuration;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use pancetta_core::time::UtcTimestamp;
use tokio::time::{interval, sleep};
use tracing::{debug, info, warn};

use codec::{InMsg, OutMsg};
use pancetta_config::WsjtxUdpConfig;
use pancetta_core::DiagnosticLevel;
use pancetta_ft8::Ft8Message;
use pancetta_tui::app::{AUDIO_PASSBAND_MAX_HZ, AUDIO_PASSBAND_MIN_HZ};

use crate::message_bus::{ComponentId, ComponentMessage, MessageBus, MessageType, QsoMessage};

/// Heartbeat cadence (protocol notes §1: every 15s, starting immediately at
/// boot — `tokio::time::interval`'s first tick fires immediately).
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

/// Status sampling cadence (protocol notes §5: sample on a 1s timer, emit
/// only on change).
const STATUS_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// A decode within this many ms of "now" counts as `Decoding = true`.
const DECODING_WINDOW_MS: u64 = 2_000;

/// Idle receive timeout. Timers remain selectable while receive is pending;
/// this does not rate-limit a continuously readable socket.
const INBOUND_POLL_TIMEOUT: Duration = Duration::from_millis(200);

/// `Heartbeat.Version` string pancetta advertises. JTAlert reads this field
/// (⚑ protocol notes §7); a plausible WSJT-X-shaped version avoids
/// triggering any version-gated warning in companion apps.
const HEARTBEAT_VERSION: &str = "2.6.1";

/// Cap on the retained-decode ring used to answer Replay(7) (protocol notes
/// §5: "Retain decodes until you emit Clear") — matches the TUI's decode
/// channel bound so this never grows without limit across a long idle
/// session. Oldest entry evicted once a new decode would exceed this.
const DECODE_RING_CAPACITY: usize = 500;
const REPLAY_MIN_INTERVAL: Duration = Duration::from_secs(1);

impl super::ApplicationCoordinator {
    /// Start the WSJT-X UDP companion-protocol component.
    ///
    /// Lifecycle mirrors `start_pskreporter_component` exactly:
    /// `enabled = false` (default) — or any `--replay` run ⇒ no socket is
    /// ever bound; a bus-drain task keeps the `ComponentId::WsjtxUdp`
    /// channel open so the decoder
    /// fan-out never backs up against a channel with no reader. `enabled =
    /// true` ⇒ snapshot config, open the socket, emit an immediate Status
    /// (GridTracker instance-validity rule — protocol notes §5: an instance
    /// is valid only after its first Status), then loop: draining the bus
    /// (mapping each decode to Decode(2), retaining it in a 500-entry ring,
    /// and emitting it), a 15s Heartbeat (+ Status right after each one)
    /// and a 1s change-driven Status sample (both also sample the dial
    /// frequency for Clear-on-band-change), and polling for inbound
    /// datagrams (answering admitted Replay(7) at most once per second
    /// by re-emitting the ring with `New=false` then a Status). Emits Close(6) on loop exit.
    pub(crate) async fn start_wsjtx_udp_component(&mut self) -> Result<()> {
        // `--replay` decodes are historical off-air captures, but every
        // Decode(2) datagram built from them is stamped with the current
        // slot's wall clock. Broadcasting those would feed replayed traffic
        // to GridTracker/JTAlert (and anything else listening) as live
        // reception, which those apps log and upload onward. Same class as
        // the PSKReporter and cqdx.io gates -- see
        // `ApplicationCoordinator::replay_mode`. Take the existing drain-only
        // path so no socket is ever bound.
        let replay_mode = self.replay_mode();

        let config = self.config.read().await;
        if replay_mode || !config.network.wsjtx_udp.enabled {
            if replay_mode {
                info!("Replay mode: WSJT-X UDP companion protocol suppressed -- replayed decodes are not live spots");
            } else {
                info!("WSJT-X UDP companion protocol disabled in configuration");
            }
            drop(config);
            self.spawn_wsjtx_drain_task().await?;
            return Ok(());
        }

        let cfg = config.network.wsjtx_udp.clone();
        let station_ids = StationIds {
            de_call: config.station.callsign.clone(),
            de_grid: config.station.grid_square.clone(),
        };
        // Stamped into QSOLogged's TxPower field the same way qso.rs stamps
        // it into every rendered ADIF record's TX_PWR.
        let station_power_watts = config.station.power_watts;
        let attribution_comment = config.logging.attribution_comment;
        drop(config);

        let socket = match open_socket(&cfg) {
            Ok(s) => s,
            Err(e) => {
                // Fail-safe, not fail-closed-app: a bad destination/interface
                // shouldn't crash the whole station. Fall back to the same
                // drain-only shape as the disabled path so the channel still
                // has a reader.
                warn!("WSJT-X UDP: failed to open socket ({e}); component disabled for this run");
                self.spawn_wsjtx_drain_task().await?;
                return Ok(());
            }
        };

        let dest: SocketAddr = cfg
            .destination
            .parse()
            .context("invalid wsjtx_udp destination")?;

        info!(
            "Starting WSJT-X UDP companion component (destination: {}, id: \"{}\")",
            cfg.destination, cfg.instance_id
        );

        // When `allow_tx_initiation` is on, THIS channel's own remote-TX
        // consent bit in the shared arm is on (see the constructor +
        // station-agent seeding sites; consent is per channel, PAN-98).
        // Surface it as a startup diagnostic so the operator sees, in the TUI,
        // that a GridTracker/UDP Reply can now initiate an (arm-gated) on-air
        // QSO.
        if cfg.allow_tx_initiation {
            emit_diagnostic(
                &self.message_bus,
                DiagnosticLevel::Warn,
                "WSJT-X UDP remote-TX consent on ([network.wsjtx_udp].allow_tx_initiation) \
                 — UDP Reply may initiate arm-gated QSOs"
                    .to_string(),
            )
            .await;
        }

        let (_wsjtx_tx, wsjtx_rx) = self
            .message_bus
            .create_channel(ComponentId::WsjtxUdp)
            .await?;

        let state = WsjtxState {
            operating_frequency_hz: self.operating_frequency_hz.clone(),
            active_protocol_mode: self.active_protocol_mode.clone(),
            tx_offset_hold_hz: self.tx_offset_hold_hz.clone(),
            tx_policy: self.tx_policy.clone(),
            ptt_active: self.ptt_active.clone(),
            last_decode_timestamp: self.last_decode_timestamp.clone(),
        };

        let qso_manager = self.qso_manager_watch.subscribe();
        let latest_tx_intent = self.latest_tx_intent.clone();
        let instance_id = cfg.instance_id.clone();
        let shutdown = self.shutdown_signal.clone();
        // Task 6 (inbound dispatch): the audit trail (`emit_diagnostic`) and
        // HaltTx's immediate-stop effect both need these — cloned here, the
        // same pattern as every other `Arc`/`MessageBus` handoff into this
        // spawned task.
        let message_bus = self.message_bus.clone();
        let abort_current_tx = self.abort_current_tx.clone();
        // PAN-103: the shared arm's WsjtxUdp consent bit is this channel's
        // LIVE consent. Gate 2 (below) reads it per inbound Reply so a saved
        // `[network.wsjtx_udp] enabled`/`allow_tx_initiation` edit reaches
        // the running task; the `cfg` snapshot above stays authoritative for
        // the restart-required socket/source settings.
        let remote_tx_arm = self.remote_tx_arm.clone();

        // Task 5 (QSOLogged/LoggedADIF): `qso.rs` populates this field
        // synchronously while constructing `QsoManager`, before
        // `start_qso_component` returns (see the `wsjtx_qso_events_rx` doc
        // comment on `ApplicationCoordinator`). Taken here (not earlier) so
        // the disabled/socket-open-failure early returns above leave it
        // untouched.
        let qso_events_handoff = self.wsjtx_qso_events_rx.take();

        let wsjtx_handle = tokio::spawn(async move {
            // GridTracker instance-validity rule (protocol notes §5): the
            // FIRST Status this session emits must precede any Decode —
            // send it synchronously here, before the loop (and therefore
            // before any future Decode fan-in drained from `wsjtx_rx`) ever
            // gets a chance to run.
            let initial_snapshot = sample_status(&state, &qso_manager, &latest_tx_intent).await;
            let initial_status = build_status(&initial_snapshot, &station_ids);
            let mut last_status = initial_status.encode(&instance_id);
            if let Err(e) = socket.send_to(&last_status, dest).await {
                warn!("WSJT-X UDP: initial Status send failed: {e}");
            }

            // Task 5: `qso_events_handoff` is already the resolved
            // `broadcast::Receiver` (populated synchronously by
            // `start_qso_component`, before this task was ever spawned) — no
            // channel or timeout to resolve. `None` only when this coordinator
            // run never wired one up (e.g. a unit test constructing
            // `ApplicationCoordinator` without going through
            // `start_qso_component`); QSOLogged/LoggedADIF simply stay
            // disabled for the run in that case — every other message type is
            // unaffected.
            let mut qso_events = qso_events_handoff;
            let mut requests = RequestState::default();
            // Renders each completed QSO's ADIF record the identical way the
            // source-of-truth writer and the per-QSO upload subscriber do
            // (`qso.rs`'s `start_adif_subscriber` / `start_qso_upload_subscriber`)
            // — no second ADIF-formatting implementation.
            let adif_processor = pancetta_qso::AdifProcessor::new()
                .with_station_power_watts(station_power_watts)
                .with_attribution_comment(attribution_comment);

            let mut heartbeat_timer = interval(HEARTBEAT_INTERVAL);
            let mut status_timer = interval(STATUS_SAMPLE_INTERVAL);
            let mut inbound_buf = [0u8; 2048];

            // Retention ring for Replay(7) support, seeded empty. Band
            // pre-seeded from the initial snapshot so the first sample never
            // spuriously fires a Clear (there's nothing to invalidate yet).
            let mut decode_ring: VecDeque<(OutMsg, StoredKey)> = VecDeque::new();
            let mut last_band = Some(band_of(initial_snapshot.dial_frequency_hz));

            'outer: while !shutdown.load(Ordering::Acquire) {
                // (c) Drain the bus channel: fan-in from the FT8 decoder
                // tap (ft8.rs, gated on `wsjtx_enabled`). Each decode is
                // mapped, retained in the ring, and emitted as Decode(2).
                loop {
                    match wsjtx_rx.try_recv() {
                        Ok(message) => {
                            if let MessageType::DecodedMessage(decoded) = message.message_type {
                                // PAN-69: unified with the QSO/autonomous
                                // receive paths on the shared band-edge
                                // predicate (`is_band_change` semantics,
                                // live dial read at the gate) — an
                                // intra-band multi-MHz retune (10m/6m) is
                                // NOT a band switch, so it must not drop a
                                // valid decode.
                                if crate::coordinator::is_stale_band_decode(
                                    decoded.captured_dial_hz,
                                    state.operating_frequency_hz.load(Ordering::Relaxed),
                                ) {
                                    debug!(
                                        "WSJT-X UDP: dropping decode captured on a prior \
                                         band (band switch happened mid-decode)"
                                    );
                                    continue;
                                }
                                let mode = pancetta_config::OperatingMode::from_u8(
                                    state.active_protocol_mode.load(Ordering::Relaxed),
                                );
                                if let Some(out) = decode_to_msg(&decoded, mode) {
                                    if let Some(key) = stored_key(&out, decoded.slot_parity) {
                                        push_decode_ring(
                                            &mut decode_ring,
                                            (out.clone(), key),
                                            DECODE_RING_CAPACITY,
                                        );
                                    }
                                    if let Err(e) =
                                        socket.send_to(&out.encode(&instance_id), dest).await
                                    {
                                        warn!("WSJT-X UDP: decode send failed: {e}");
                                    }
                                }
                            }
                        }
                        Err(crossbeam_channel::TryRecvError::Empty) => break,
                        Err(crossbeam_channel::TryRecvError::Disconnected) => {
                            debug!("WSJT-X UDP channel disconnected");
                            break 'outer;
                        }
                    }
                }

                tokio::select! {
                    // (a) 15s Heartbeat, followed by a Status (protocol
                    // notes §5: "emit ... after each Heartbeat"). Fires
                    // immediately on the very first tick (interval's
                    // documented behavior), matching "start immediately at
                    // boot".
                    _ = heartbeat_timer.tick() => {
                        let hb = OutMsg::Heartbeat {
                            max_schema: 3,
                            version: HEARTBEAT_VERSION.to_string(),
                            revision: String::new(),
                        };
                        if let Err(e) = socket.send_to(&hb.encode(&instance_id), dest).await {
                            warn!("WSJT-X UDP: heartbeat send failed: {e}");
                        }
                        let snapshot = sample_status(&state, &qso_manager, &latest_tx_intent).await;
                        if let Some(band) = band_changed(snapshot.dial_frequency_hz, last_band) {
                            last_band = Some(band);
                            decode_ring.clear();
                            if let Err(e) = socket.send_to(&OutMsg::Clear.encode(&instance_id), dest).await {
                                warn!("WSJT-X UDP: Clear send failed: {e}");
                            }
                        }
                        let encoded = build_status(&snapshot, &station_ids).encode(&instance_id);
                        if let Err(e) = socket.send_to(&encoded, dest).await {
                            warn!("WSJT-X UDP: post-heartbeat status send failed: {e}");
                        }
                        last_status = encoded;
                    }
                    // (b) 1s Status sample, emitted only when the encoded
                    // bytes changed since the last send (protocol notes §5).
                    // Also the band-change sampler: a dial-frequency move
                    // into a new MHz bucket invalidates the retained ring.
                    _ = status_timer.tick() => {
                        let snapshot = sample_status(&state, &qso_manager, &latest_tx_intent).await;
                        if let Some(band) = band_changed(snapshot.dial_frequency_hz, last_band) {
                            last_band = Some(band);
                            decode_ring.clear();
                            if let Err(e) = socket.send_to(&OutMsg::Clear.encode(&instance_id), dest).await {
                                warn!("WSJT-X UDP: Clear send failed: {e}");
                            }
                        }
                        let encoded = build_status(&snapshot, &station_ids).encode(&instance_id);
                        if encoded != last_status {
                            if let Err(e) = socket.send_to(&encoded, dest).await {
                                warn!("WSJT-X UDP: status send failed: {e}");
                            }
                            last_status = encoded;
                        }
                    }
                    // (d) Inbound poll: decode, gate, dispatch. Bad-magic
                    // datagrams are dropped silently (`InMsg::decode` ->
                    // `None`); a mismatched `id` is debug-logged and ignored
                    // (protocol notes §5 "Id targeting" — this instance isn't
                    // who the request was addressed to); everything else
                    // passes through the fail-closed source gate
                    // (`request_allowed`) before dispatch, with a Warn
                    // diagnostic on refusal. `HaltTx`, `Replay`, and `Reply`
                    // (remote QSO initiation — the five-gate model) are all
                    // honored here; a Reply that fails any of gates 2/4/5 is
                    // refused-with-audit, never partially acted on.
                    // Every honored AND refused request gets a retained
                    // `DiagnosticEvent` (design spec's audit-trail
                    // requirement). The timeout bounds idle receive waits;
                    // Replay output has its own skip-only budget.
                    recv = tokio::time::timeout(INBOUND_POLL_TIMEOUT, socket.recv_from(&mut inbound_buf)) => {
                        if let Ok(Ok((n, from))) = recv {
                            match InMsg::decode(&inbound_buf[..n]) {
                                Some((id, _msg)) if id != instance_id => {
                                    debug!(
                                        "WSJT-X UDP: {} inbound bytes from {} addressed to id \
                                         {:?} (this instance is {:?}), ignored",
                                        n, from, id, instance_id
                                    );
                                }
                                Some((_id, msg)) if !requests.admit(&cfg, from, &dest, &msg) => {
                                    emit_diagnostic(
                                        &message_bus,
                                        DiagnosticLevel::Warn,
                                        format!(
                                            "refused request from {}: {}",
                                            from,
                                            msg_type_label(&msg)
                                        ),
                                    )
                                    .await;
                                }
                                Some((_id, InMsg::HaltTx { auto_tx_only })) => {
                                    // Drop-stale-TX / emergency-stop posture:
                                    // the abort flag is set unconditionally
                                    // and immediately — the TX worker's
                                    // `interruptible_sleep` wakes within
                                    // ~50ms regardless of `AutoTxOnly`
                                    // (protocol notes §4 IN HaltTx: "false =
                                    // stop TX immediately; true = only
                                    // disable auto-transmit" — the in-flight
                                    // transmission itself is stopped either
                                    // way; `AutoTxOnly=true` only skips
                                    // clearing the QSO/CQ *sources* below).
                                    abort_current_tx.store(true, Ordering::Release);
                                    if !auto_tx_only {
                                        let cancel_all = ComponentMessage::new(
                                            ComponentId::WsjtxUdp,
                                            ComponentId::Qso,
                                            MessageType::QsoMessage(QsoMessage::CancelAllQsos),
                                            Instant::now(),
                                        );
                                        if let Err(e) = message_bus.send_message(cancel_all).await {
                                            warn!(
                                                "WSJT-X UDP: HaltTx: failed to send \
                                                 CancelAllQsos: {e}"
                                            );
                                        }
                                        let stop_cq = ComponentMessage::new(
                                            ComponentId::WsjtxUdp,
                                            ComponentId::Qso,
                                            MessageType::QsoMessage(QsoMessage::StopCq),
                                            Instant::now(),
                                        );
                                        if let Err(e) = message_bus.send_message(stop_cq).await {
                                            warn!(
                                                "WSJT-X UDP: HaltTx: failed to send StopCq: {e}"
                                            );
                                        }
                                    }
                                    emit_diagnostic(
                                        &message_bus,
                                        DiagnosticLevel::Info,
                                        format!(
                                            "HaltTx from {from} honored (AutoTxOnly={auto_tx_only})"
                                        ),
                                    )
                                    .await;
                                }
                                Some((_id, InMsg::Replay)) => {
                                    if !requests.replay_allowed(Instant::now()) {
                                        emit_diagnostic(&message_bus, DiagnosticLevel::Info,
                                            format!("Replay from {from} ignored (rate-limited; minimum interval 1s)")).await;
                                        continue;
                                    }
                                    for (out, _key) in &decode_ring {
                                        if let Some(replay) = as_replay(out) {
                                            if let Err(e) = socket
                                                .send_to(&replay.encode(&instance_id), dest)
                                                .await
                                            {
                                                warn!("WSJT-X UDP: replay decode send failed: {e}");
                                            }
                                        }
                                    }
                                    let encoded = build_status(&sample_status(&state, &qso_manager, &latest_tx_intent).await, &station_ids).encode(&instance_id);
                                    if let Err(e) = socket.send_to(&encoded, dest).await {
                                        warn!("WSJT-X UDP: post-replay status send failed: {e}");
                                    }
                                    last_status = encoded;
                                    emit_diagnostic(
                                        &message_bus,
                                        DiagnosticLevel::Info,
                                        format!("Replay from {from} honored"),
                                    )
                                    .await;
                                }
                                Some((_id, reply @ InMsg::Reply { .. })) => {
                                    // Remote QSO initiation — the design spec's
                                    // five ANDed fail-closed gates (numbered per
                                    // the design spec's "Remote QSO initiation"
                                    // section, not the order checks run in):
                                    // gate 1 (`accept_udp_requests`) and gate 3
                                    // (source filter) were already enforced by
                                    // the `!request_allowed` refusal arm ABOVE,
                                    // so only allowed, id-matched Replies reach
                                    // here. Gate 2 (`allow_tx_initiation`) and
                                    // gate 4 (`TxPolicy::allows_initiation()`)
                                    // are applied below; gate 5 is the TX
                                    // worker's `remote_tx_permitted` fail-closed
                                    // arm check, applied downstream of the
                                    // `StartQso` this handler sends. The
                                    // retained-decode match (`reply_to_call`,
                                    // "does it echo a decode we emitted?") is
                                    // an additional hard precondition the spec
                                    // doesn't number — it must pass regardless
                                    // of gate state. ANY failure ⇒
                                    // refuse-with-audit, no side effect.
                                    // Gate 2 (`allow_tx_initiation`) reads
                                    // the channel's LIVE consent bit from
                                    // the shared arm — the same bit
                                    // `apply_security_config` flips (audited)
                                    // when `[network.wsjtx_udp].enabled`/
                                    // `allow_tx_initiation` is saved — so the
                                    // advertised live toggle controls
                                    // Reply-initiated QSO creation here too,
                                    // in both directions, instead of the
                                    // startup `cfg` snapshot. (A poisoned
                                    // lock still yields the state, mirroring
                                    // the config-apply path; a poisoned arm
                                    // refuses all remote TX anyway.)
                                    let allow_tx_initiation = {
                                        let st = match remote_tx_arm.lock() {
                                            Ok(guard) => guard,
                                            Err(poisoned) => poisoned.into_inner(),
                                        };
                                        st.channel_consent(
                                            pancetta_agent::arm::ConsentChannel::WsjtxUdp,
                                        )
                                    };
                                    match reply_to_call(&reply, &decode_ring) {
                                        None => {
                                            emit_diagnostic(
                                                &message_bus,
                                                DiagnosticLevel::Warn,
                                                format!(
                                                    "Reply from {from} matched no retained \
                                                     decode — ignored"
                                                ),
                                            )
                                            .await;
                                        }
                                        Some(intent) if !allow_tx_initiation || !intent.is_cq => {
                                            // Non-CQ replies are targeting-only
                                            // upstream too (protocol notes §5);
                                            // v1 treats both !consent and
                                            // !is_cq as refusal-with-audit
                                            // rather than partial action.
                                            emit_diagnostic(
                                                &message_bus,
                                                DiagnosticLevel::Warn,
                                                format!(
                                                    "Reply({}) from {from} refused: \
                                                     allow_tx_initiation={}, is_cq={}",
                                                    intent.callsign,
                                                    allow_tx_initiation,
                                                    intent.is_cq
                                                ),
                                            )
                                            .await;
                                        }
                                        Some(intent) => {
                                            let policy = pancetta_core::TxPolicy::from_u8(
                                                state.tx_policy.load(Ordering::Acquire),
                                            );
                                            if !policy.allows_initiation() {
                                                emit_diagnostic(
                                                    &message_bus,
                                                    DiagnosticLevel::Warn,
                                                    format!(
                                                        "Reply({}) from {from} refused: \
                                                         TX policy {policy:?}",
                                                        intent.callsign
                                                    ),
                                                )
                                                .await;
                                            } else {
                                                // All five gates passed.
                                                // remote_origin: true ⇒ every
                                                // frame is TxOrigin::Remote ⇒
                                                // arm-gated fail-closed in the
                                                // TX worker + parity-admitted +
                                                // dup-checked in the QSO engine.
                                                // Never TxOrigin::Local (repo
                                                // invariant).
                                                let msg = ComponentMessage::new(
                                                    ComponentId::WsjtxUdp,
                                                    ComponentId::Qso,
                                                    MessageType::QsoMessage(
                                                        QsoMessage::StartQso {
                                                            callsign: intent.callsign.clone(),
                                                            frequency: intent.frequency_hz,
                                                            dx_parity: intent.dx_parity,
                                                            remote_origin: true,
                                                            // WSJT-X UDP is a different remote-TX
                                                            // producer than the station-agent's
                                                            // multi-client path and has no client
                                                            // identity to bind (PAN-91 only adds
                                                            // the stricter identity check when
                                                            // `Some` is present) — `None` here
                                                            // preserves this path's pre-existing
                                                            // boolean-only arm-gate behavior.
                                                            remote_client_key_id: None,
                                                            dx_offset_unknown: false,
                                                        },
                                                    ),
                                                    Instant::now(),
                                                );
                                                if let Err(e) =
                                                    message_bus.send_message(msg).await
                                                {
                                                    warn!(
                                                        "WSJT-X UDP: Reply StartQso send \
                                                         failed: {e}"
                                                    );
                                                } else {
                                                    emit_diagnostic(
                                                        &message_bus,
                                                        DiagnosticLevel::Info,
                                                        format!(
                                                            "GridTracker/UDP Reply → calling \
                                                             {} (remote-origin, arm-gated)",
                                                            intent.callsign
                                                        ),
                                                    )
                                                    .await;
                                                }
                                            }
                                        }
                                    }
                                }
                                Some((_id, msg)) => {
                                    debug!(
                                        "WSJT-X UDP: {} inbound bytes from {} ({}), no action",
                                        n,
                                        from,
                                        msg_type_label(&msg)
                                    );
                                }
                                None => {
                                    debug!(
                                        "WSJT-X UDP: {} inbound bytes from {} (undecodable, ignored)",
                                        n, from
                                    );
                                }
                            }
                        }
                    }
                    // (e) Task 5: QSOLogged(5) + LoggedADIF(12) on QSO
                    // completion. `qso_events` is `None` whenever the
                    // handoff never resolved (disabled at this coordinator
                    // level, timed out, or the sender was dropped); the
                    // `pending()` branch below then simply never fires,
                    // leaving this arm permanently idle without busy-looping
                    // the select.
                    qso_ev = async {
                        match qso_events.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match qso_ev {
                            Ok(pancetta_qso::QsoEvent::QsoCompleted { metadata, .. }) => {
                                let adif_qso = adif_processor
                                    .qso_to_shared_adif(&metadata, metadata.contest_info.as_ref());
                                match adif_processor.generate_record(&adif_qso) {
                                    Ok(record) => {
                                        let (qso_logged, logged_adif) =
                                            qso_to_msgs(&metadata, station_power_watts, record);
                                        if let Err(e) = socket
                                            .send_to(&qso_logged.encode(&instance_id), dest)
                                            .await
                                        {
                                            warn!("WSJT-X UDP: QSOLogged send failed: {e}");
                                        }
                                        if let Err(e) = socket
                                            .send_to(&logged_adif.encode(&instance_id), dest)
                                            .await
                                        {
                                            warn!("WSJT-X UDP: LoggedADIF send failed: {e}");
                                        }
                                    }
                                    Err(e) => {
                                        warn!(
                                            "WSJT-X UDP: skipping QSOLogged/LoggedADIF for QSO {}: \
                                             ADIF render failed: {e}",
                                            metadata.qso_id,
                                        );
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                                warn!("WSJT-X UDP: QSO-event stream lagged by {n} events");
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                                debug!("WSJT-X UDP: QSO-event stream closed");
                                qso_events = None;
                            }
                        }
                    }
                }
            }

            let close = OutMsg::Close.encode(&instance_id);
            if let Err(e) = socket.send_to(&close, dest).await {
                warn!("WSJT-X UDP: Close send failed: {e}");
            }
            info!("WSJT-X UDP component stopped");
            Ok(())
        });

        self.named_task_handles
            .push((ComponentId::WsjtxUdp, wsjtx_handle));
        info!("WSJT-X UDP component started");
        Ok(())
    }

    /// Spawn the disabled-path drain task: creates the `ComponentId::WsjtxUdp`
    /// channel with no real reader beyond a discard loop, so a sender (the
    /// decoder fan-out, once wired) never fills the channel and floods
    /// "Channel full" warnings — same rationale as
    /// `start_pskreporter_component`'s disabled path (`psk_reporter.rs`).
    async fn spawn_wsjtx_drain_task(&mut self) -> Result<()> {
        let (_drain_tx, drain_rx) = self
            .message_bus
            .create_channel(ComponentId::WsjtxUdp)
            .await?;
        let shutdown = self.shutdown_signal.clone();
        let drain_handle = tokio::spawn(async move {
            while !shutdown.load(Ordering::Acquire) {
                loop {
                    match drain_rx.try_recv() {
                        Ok(_) => {}
                        Err(crossbeam_channel::TryRecvError::Empty) => break,
                        Err(crossbeam_channel::TryRecvError::Disconnected) => {
                            debug!("WSJT-X UDP drain channel disconnected");
                            return Ok(());
                        }
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
            Ok(())
        });
        self.named_task_handles
            .push((ComponentId::WsjtxUdp, drain_handle));
        Ok(())
    }
}

/// Shared atomics the component task samples into a [`StatusSnapshot`] on
/// every Heartbeat and every 1s Status tick. Cloned `Arc`s captured by the
/// spawned task at component-start time — the same pattern as every other
/// coordinator component (`psk_reporter.rs`'s `psk_operating_freq`, etc.).
struct WsjtxState {
    operating_frequency_hz: Arc<AtomicU64>,
    active_protocol_mode: Arc<AtomicU8>,
    tx_offset_hold_hz: Arc<AtomicU64>,
    tx_policy: Arc<AtomicU8>,
    ptt_active: Arc<AtomicBool>,
    last_decode_timestamp: Arc<AtomicU64>,
}

impl WsjtxState {
    /// Sample every atomic into a plain [`StatusSnapshot`] `build_status`
    /// can map onto the wire message. Kept as a thin, mostly-mechanical
    /// translation — the actual field-mapping logic (and its tests) lives
    /// in `build_status`.
    fn sample(&self) -> StatusSnapshot {
        let mode = pancetta_config::OperatingMode::from_u8(
            self.active_protocol_mode.load(Ordering::Relaxed),
        );
        let policy = pancetta_core::TxPolicy::from_u8(self.tx_policy.load(Ordering::Relaxed));
        let last_decode_ms = self.last_decode_timestamp.load(Ordering::Relaxed);
        let now_ms = super::now_epoch_ms();
        let decoding =
            last_decode_ms != 0 && now_ms.saturating_sub(last_decode_ms) <= DECODING_WINDOW_MS;

        StatusSnapshot {
            dial_frequency_hz: self.operating_frequency_hz.load(Ordering::Relaxed),
            mode: super::mode_str(mode),
            tx_df_hz: self.tx_offset_hold_hz.load(Ordering::Relaxed) as u32,
            tx_enabled: policy.allows_any_tx(),
            transmitting: self.ptt_active.load(Ordering::Relaxed),
            decoding,
            contact: ContactStatus::default(),
        }
    }
}

/// Plain snapshot of the atomics sampled into a Status message. Kept
/// separate from the atomics themselves so [`build_status`] — the mapping
/// from sampled values to wire fields — is a pure, easily-tested function
/// with no `Arc`/`Ordering` involved.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StatusSnapshot {
    /// `operating_frequency_hz` (mod.rs) — the rig dial frequency in Hz.
    pub(crate) dial_frequency_hz: u64,
    /// `mode_str(OperatingMode::from_u8(active_protocol_mode))`.
    pub(crate) mode: &'static str,
    /// `tx_offset_hold_hz` — the operator-held TX audio offset in Hz.
    pub(crate) tx_df_hz: u32,
    /// `TxPolicy::from_u8(tx_policy).allows_any_tx()`.
    pub(crate) tx_enabled: bool,
    /// `ptt_active`.
    pub(crate) transmitting: bool,
    /// `true` when `last_decode_timestamp` is within the last 2s.
    pub(crate) decoding: bool,
    contact: ContactStatus,
}

/// All contact fields are selected together; an empty selection clears them.
#[derive(Debug, Clone, Default, PartialEq)]
struct ContactStatus {
    dx_call: String,
    report: String,
    dx_grid: String,
    rx_df: u32,
    tx_message: String,
}

fn select_status_qso<'a>(
    qsos: &'a [(pancetta_qso::QsoId, pancetta_qso::QsoProgress)],
    mode: &str,
) -> Option<&'a (pancetta_qso::QsoId, pancetta_qso::QsoProgress)> {
    qsos.iter()
        .filter(|(_, q)| {
            q.state.is_active()
                && q.metadata.mode == mode
                && q.metadata
                    .their_callsign
                    .as_ref()
                    .is_some_and(|call| !call.is_empty())
        })
        .min_by_key(|(id, q)| (q.metadata.start_time, id.to_string()))
}

fn contact_status(
    selected: Option<&(pancetta_qso::QsoId, pancetta_qso::QsoProgress)>,
    intents: &std::sync::RwLock<std::collections::HashMap<String, super::LatestTxIntent>>,
) -> ContactStatus {
    let Some((id, qso)) = selected else {
        return ContactStatus::default();
    };
    let metadata = &qso.metadata;
    let rx = metadata.partner_freq.unwrap_or(metadata.frequency);
    ContactStatus {
        dx_call: metadata.their_callsign.clone().unwrap_or_default(),
        report: match &qso.state {
            pancetta_qso::QsoState::WaitingForReport { our_report, .. }
            | pancetta_qso::QsoState::SendingReport { our_report, .. }
            | pancetta_qso::QsoState::WaitingForConfirmation { our_report, .. }
            | pancetta_qso::QsoState::SendingConfirmation { our_report, .. } => Some(*our_report),
            _ => metadata.reports.sent,
        }
        .map(|report| format!("{report:+03}"))
        .unwrap_or_default(),
        dx_grid: metadata.grids.theirs.clone().unwrap_or_default(),
        rx_df: if rx.is_finite() && rx >= 0.0 && rx <= u32::MAX as f64 {
            rx.round() as u32
        } else {
            0
        },
        tx_message: intents
            .read()
            .ok()
            .and_then(|map| {
                map.get(&super::active_tx_qso_key(&id.to_string()))
                    .filter(|i| i.request_queued)
                    .map(|i| i.message_text.clone())
            })
            .unwrap_or_default(),
    }
}

async fn sample_status(
    state: &WsjtxState,
    manager_watch: &tokio::sync::watch::Receiver<Option<pancetta_qso::QsoManager>>,
    intents: &std::sync::RwLock<std::collections::HashMap<String, super::LatestTxIntent>>,
) -> StatusSnapshot {
    let mut snapshot = state.sample();
    // Release the watch borrow before awaiting the manager's snapshot lock.
    let manager = manager_watch.borrow().clone();
    if let Some(manager) = manager {
        let qsos = manager.get_active_qsos().await;
        snapshot.contact = contact_status(select_status_qso(&qsos, snapshot.mode), intents);
    }
    snapshot
}

/// Station identity fields sampled once from config at component start,
/// mirroring the PSKReporter pattern (`psk_reporter.rs`: callsign/grid
/// snapshotted before the config read-lock is dropped).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct StationIds {
    /// `config.station.callsign`.
    pub(crate) de_call: String,
    /// `config.station.grid_square`.
    pub(crate) de_grid: String,
}

/// Map a [`StatusSnapshot`] + [`StationIds`] onto the wire `Status` message
/// (protocol notes §4 OUT table — all 21 fields). This is intentionally a
/// pure function: no atomics, no I/O, no coordinator state — so field
/// mapping is exhaustively unit-tested without a socket or running
/// coordinator.
///
pub(crate) fn build_status(snapshot: &StatusSnapshot, ids: &StationIds) -> OutMsg {
    OutMsg::Status {
        dial_frequency: snapshot.dial_frequency_hz,
        mode: snapshot.mode.to_string(),
        dx_call: snapshot.contact.dx_call.clone(),
        report: snapshot.contact.report.clone(),
        tx_mode: snapshot.mode.to_string(),
        tx_enabled: snapshot.tx_enabled,
        transmitting: snapshot.transmitting,
        decoding: snapshot.decoding,
        rx_df: snapshot.contact.rx_df,
        tx_df: snapshot.tx_df_hz,
        de_call: ids.de_call.clone(),
        de_grid: ids.de_grid.clone(),
        dx_grid: snapshot.contact.dx_grid.clone(),
        tx_watchdog: false,
        sub_mode: String::new(),
        fast_mode: false,
        special_operation_mode: 0,
        frequency_tolerance: u32::MAX,
        tr_period: match snapshot.mode {
            "FT8" => 15,
            "FT4" => 7,
            _ => u32::MAX,
        },
        configuration_name: "Default".to_string(),
        tx_message: snapshot.contact.tx_message.clone(),
    }
}

/// Minimal decode-identity triple used to match an echoed `Reply(4)`
/// against a retained decode (protocol notes §4 IN Reply: "Message + Time +
/// DeltaFrequency uniquely identify a decode in practice"). Built and
/// retained alongside each ring entry; [`reply_to_call`] matches an inbound
/// Reply against it — an additional hard precondition of the remote-
/// initiation model, not one of its five numbered gates (see the design
/// spec's "Remote QSO initiation" section for the canonical numbering).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredKey {
    /// Same value as the paired `OutMsg::Decode`'s `time_ms`.
    pub(crate) time_ms: u32,
    /// Same value as the paired `OutMsg::Decode`'s `delta_freq`.
    pub(crate) delta_freq: u32,
    /// Same value as the paired `OutMsg::Decode`'s `message`.
    pub(crate) message: String,
    /// The decoder's own authoritative slot parity for this decode
    /// (`DecodedMessage::slot_parity`, set in `ft8.rs` from the slot the DSP
    /// cut the decode window from, `DecodeWindow::slot`; PAN-477). Carried
    /// verbatim from the `DecodedMessage` this entry was built from;
    /// [`reply_to_call`] reads it
    /// straight off a matched entry rather than re-deriving parity from
    /// `time_ms` (which is stamped at decode-completion time, already past
    /// the slot boundary, and would floor into the wrong 15s slot under
    /// decode latency).
    pub(crate) slot_parity: Option<pancetta_core::slot::SlotParity>,
}

/// Map a live FT8 decode onto the wire `Decode` message (protocol notes §4
/// OUT table). Pure — no atomics, no I/O, `mode` passed in explicitly — so
/// field mapping is exhaustively unit-tested without a running component.
///
/// FT8 DeltaTime uses WSJT-X's scale. FT4 uses the published "+" glyph;
/// FT2 has no supported UDP glyph.
pub(crate) fn decode_to_msg(
    d: &pancetta_ft8::DecodedMessage,
    mode: pancetta_config::OperatingMode,
) -> Option<OutMsg> {
    let glyph = match mode {
        pancetta_config::OperatingMode::Ft8 => "~",
        pancetta_config::OperatingMode::Ft4 => "+",
        pancetta_config::OperatingMode::Ft2 => return None,
    };
    Some(OutMsg::Decode {
        new: true,
        time_ms: time_ms_since_midnight_utc(d.timestamp),
        snr: d.snr_db.round() as i32,
        delta_time: crate::coordinator::wsjtx_dt::wsjtx_scale_dt_s(
            d,
            crate::coordinator::protocol_from_mode(mode),
        ),
        delta_freq: d.frequency_offset as u32,
        mode: glyph.to_string(),
        message: d.text.clone(),
        low_confidence: false,
        off_air: false,
    })
}

/// `QTime` wire value for a decode: milliseconds since midnight UTC of
/// `t` (protocol notes §3 QTime / §4 Decode `Time`).
fn time_ms_since_midnight_utc(t: SystemTime) -> u32 {
    let datetime = UtcTimestamp::try_from(t).expect("system time is within jiff's range");
    (datetime.hour() * 3_600 + datetime.minute() * 60 + datetime.second()) * 1_000
        + datetime.subsec_nanosecond() / 1_000_000
}

/// Extract the `StoredKey` for a just-built `Decode` message. `None` for
/// any other `OutMsg` variant (defensive — only ever called right after
/// [`decode_to_msg`] returns `Some`).
///
/// `slot_parity` is the source `DecodedMessage`'s own authoritative
/// `slot_parity` field — passed in verbatim, never re-derived from `out`'s
/// `time_ms`, so the retained key carries the same parity the decoder itself
/// computed (see [`StoredKey::slot_parity`]).
fn stored_key(
    out: &OutMsg,
    slot_parity: Option<pancetta_core::slot::SlotParity>,
) -> Option<StoredKey> {
    match out {
        OutMsg::Decode {
            time_ms,
            delta_freq,
            message,
            ..
        } => Some(StoredKey {
            time_ms: *time_ms,
            delta_freq: *delta_freq,
            message: message.clone(),
            slot_parity,
        }),
        _ => None,
    }
}

/// Push a new decode into the retention ring, evicting the oldest entry(s)
/// once the ring exceeds `cap`. Pure — the ring and cap are passed in
/// explicitly — so eviction behavior is unit-tested without a running
/// component/socket.
fn push_decode_ring(
    ring: &mut VecDeque<(OutMsg, StoredKey)>,
    entry: (OutMsg, StoredKey),
    cap: usize,
) {
    ring.push_back(entry);
    while ring.len() > cap {
        ring.pop_front();
    }
}

/// Integer-MHz-bucket approximation of "band", sufficient for detecting
/// the kind of frequency change that invalidates a band-activity window
/// (brief: "integer MHz bucket is sufficient" — a full band-plan lookup
/// isn't needed here).
fn band_of(dial_hz: u64) -> u64 {
    dial_hz / 1_000_000
}

/// Decide whether the sampled dial frequency has moved to a new band
/// bucket relative to `last_band`. Returns `Some(new_band)` when a
/// Clear-on-band-change should fire (and `last_band` should be updated to
/// it), `None` when the band is unchanged. Pure — no I/O — so band-change
/// detection is unit-tested without a socket.
fn band_changed(dial_hz: u64, last_band: Option<u64>) -> Option<u64> {
    let band = band_of(dial_hz);
    if last_band == Some(band) {
        None
    } else {
        Some(band)
    }
}

// PAN-67 review round 5, unified by PAN-69: stale-band decode rejection
// here uses the SHARED coordinator predicate
// (`super::is_stale_band_decode`, `is_band_change` band-edge semantics,
// live dial read at the gate) — the same check the QSO and autonomous
// receive paths use, so all three consumers agree exactly on what "a
// different band" means. Decoding is real CPU work with a wall-clock gap
// after window-close, so a band switch mid-decode can otherwise land an
// old-band decode in the ring right after `Clear` already invalidated it
// for the new band — GridTracker/JTAlert would then interpret its offset
// against the NEW Status dial, and with `allow_tx_initiation` on, a Reply
// could match that retained entry and send `StartQso` on the wrong band.

/// Rebuild a retained `Decode` for Replay(7): every field verbatim except
/// `New`, forced to `false` (protocol notes §4 IN Replay: "re-emitting
/// every decode still in the band-activity window as Decode(2) with
/// New=false"). `None` for any non-`Decode` `OutMsg` (defensive — the ring
/// only ever holds `Decode` entries).
fn as_replay(out: &OutMsg) -> Option<OutMsg> {
    match out.clone() {
        OutMsg::Decode {
            time_ms,
            snr,
            delta_time,
            delta_freq,
            mode,
            message,
            low_confidence,
            off_air,
            ..
        } => Some(OutMsg::Decode {
            new: false,
            time_ms,
            snr,
            delta_time,
            delta_freq,
            mode,
            message,
            low_confidence,
            off_air,
        }),
        _ => None,
    }
}

/// A remote QSO-initiation intent derived from a `Reply(4)` that matched a
/// retained decode. Pure result of [`reply_to_call`] — no atomics, no I/O — so
/// the match + CQ-extraction logic is exhaustively unit-tested without a
/// running component. The handler turns an allowed CQ/QRZ intent into
/// `QsoMessage::StartQso { remote_origin: true }` (gates 2 and 4 checked in
/// the handler first; gate 5, the TX worker's arm check, applies downstream).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallIntent {
    /// The DX station we would call — the CQ/QRZ caller for a CQ, or the
    /// message sender otherwise (only CQ/QRZ intents are ever acted on).
    pub(crate) callsign: String,
    /// TX **audio offset** in Hz within the FT8 passband, clamped to
    /// `[AUDIO_PASSBAND_MIN_HZ, AUDIO_PASSBAND_MAX_HZ]` exactly like the TUI
    /// CallStation path (`app.rs::get_selected_station`). `StartQso.frequency`
    /// is an audio offset, NOT an absolute RF frequency — comfortably within
    /// the modulator's real `MAX_FREQUENCY_DEVIATION` (3100 Hz).
    pub(crate) frequency_hz: u64,
    /// `true` iff the echoed decode is a CQ or QRZ. Only CQ/QRZ intents are
    /// TX-eligible; every other match is refused-with-audit (checked
    /// alongside gate 2, `allow_tx_initiation`, in the handler).
    pub(crate) is_cq: bool,
    /// The decoder's own authoritative slot parity for the matched decode
    /// (`StoredKey::slot_parity`, carried through unchanged — never
    /// re-derived from `time_ms`), matching CallStation's
    /// `station.slot_parity`. The QSO engine TXes on `opposite(dx_parity)` for
    /// this pounce (`desired_tx_parity = dx_parity.map(opposite)` in qso.rs).
    pub(crate) dx_parity: Option<pancetta_core::slot::SlotParity>,
}

/// Matches an inbound `Reply(4)` against the retained decode ring and, on a
/// hit, extracts the CQ/QRZ caller. This is the remote-initiation model's
/// unnumbered hard precondition (see [`CallIntent`] and the design spec's
/// "Remote QSO initiation" section for the five numbered gates) — it must
/// pass regardless of gate state. Pure — ring + reply in, `Option<CallIntent>`
/// out, no atomics/I/O — so it is exhaustively unit-tested without a socket
/// or running coordinator.
///
/// Returns `None` (⇒ the handler hard-returns, no side effect) when:
/// - `reply` is not an `InMsg::Reply` (defensive — the caller only ever
///   passes a Reply), or
/// - no retained decode matches the echoed `(message, time_ms, delta_freq)`
///   triple (protocol notes §4/§5: "Message + Time + DeltaFrequency uniquely
///   identify a decode"; an unmatched Reply is silently dropped), or
/// - the matched decode carries no extractable caller callsign.
///
/// A matched **non-CQ** decode still yields `Some` (with `is_cq = false`) so
/// the handler can refuse-with-audit rather than silently drop — the TX
/// eligibility decision (gate 2, alongside `allow_tx_initiation`) belongs to
/// the handler, not this matcher.
pub(crate) fn reply_to_call(
    reply: &InMsg,
    ring: &VecDeque<(OutMsg, StoredKey)>,
) -> Option<CallIntent> {
    let InMsg::Reply {
        time_ms,
        delta_freq,
        message,
        ..
    } = reply
    else {
        return None;
    };
    // Exact-triple match against a still-retained decode (the unnumbered hard
    // precondition, not one of the five gates). The ring is cleared on band
    // change, so a match also proves same-band relevance.
    let (_out, key) = ring.iter().find(|(_, k)| {
        k.time_ms == *time_ms && k.delta_freq == *delta_freq && &k.message == message
    })?;
    let (callsign, is_cq) = parse_cq_caller(&key.message)?;
    Some(CallIntent {
        // Reply there: the audio offset where the DX was decoded, clamped into
        // the FT8 passband identically to `app.rs::get_selected_station`.
        frequency_hz: (key.delta_freq as u64).clamp(AUDIO_PASSBAND_MIN_HZ, AUDIO_PASSBAND_MAX_HZ),
        // The decoder's own authoritative parity, carried verbatim off the
        // matched `StoredKey` — never re-derived from `time_ms` here. See
        // `StoredKey::slot_parity` for why re-derivation is unsafe (decode
        // latency can floor a raw timestamp into the wrong 15s slot).
        dx_parity: key.slot_parity,
        callsign,
        is_cq,
    })
}

/// Extract the callsign we would call from a decode's text, plus whether it is
/// a CQ/QRZ (the only TX-eligible forms). Reuses `pancetta_ft8::Ft8Message`'s
/// text parser (`from_text`) for callsign extraction — including its CQ
/// directional/DX-modifier handling (`CQ DX <call>`) — rather than a
/// hand-rolled split. `is_cq` is keyed off the first token (`CQ`/`QRZ`);
/// `QRZ` is normalized to `CQ` so the shared parser extracts the caller after
/// any modifier identically. Returns `None` when no caller can be extracted.
fn parse_cq_caller(message: &str) -> Option<(String, bool)> {
    let first = message.split_whitespace().next()?;
    let is_cq = first == "CQ" || first == "QRZ";
    // Normalize a leading QRZ to CQ so `from_text`'s CQ-modifier handling runs.
    let parsed = if first == "QRZ" {
        Ft8Message::from_text(&normalize_qrz(message))
    } else {
        Ft8Message::from_text(message)
    };
    let callsign = parsed.from_callsign?;
    Some((callsign, is_cq))
}

/// Rewrite a leading `QRZ` token to `CQ`, preserving the rest of the message
/// verbatim, so [`parse_cq_caller`] can hand it to the shared CQ parser.
fn normalize_qrz(message: &str) -> String {
    let rest = message
        .split_whitespace()
        .skip(1)
        .collect::<Vec<_>>()
        .join(" ");
    if rest.is_empty() {
        "CQ".to_string()
    } else {
        format!("CQ {rest}")
    }
}

/// Julian Day Number for a UTC instant's calendar date (protocol notes §3
/// `QDateTime`: `qint64` JDN + ms-since-midnight + timespec). Pure
/// calendar-date math, independent of time-of-day — `2020-10-30` at any
/// time of day maps to the same JDN `2459153` (protocol notes §3 golden
/// example).
///
/// Implementation: whole days since the Unix epoch (floored) plus `719163`
/// counts days since `0001-01-01` (day 1, proleptic Gregorian), the same
/// epoch/convention as
/// the civil "days since the epoch" ordinal used by every standard
/// Gregorian→JDN conversion. `1721425` is the fixed JDN-vs-days-from-CE
/// offset (equivalently: JDN of the Unix epoch `1970-01-01` is the
/// well-known `2440588`, and 1970-01-01 is day `719163` counted from 0001-01-01 as day 1; `2440588 - 719163 = 1721425`).
fn unix_to_jdn(t: UtcTimestamp) -> u64 {
    const JDN_MINUS_DAYS_FROM_CE: i64 = 1_721_425;
    const DAYS_FROM_CE_AT_UNIX_EPOCH: i64 = 719_163;
    (t.as_second().div_euclid(86_400) + DAYS_FROM_CE_AT_UNIX_EPOCH + JDN_MINUS_DAYS_FROM_CE) as u64
}

/// Map a UTC instant onto the wire `QDateTime` pair (JDN, ms-since-midnight
/// UTC). Reuses [`unix_to_jdn`] for the date half and
/// [`time_ms_since_midnight_utc`] (via the standard `UtcTimestamp ->
/// SystemTime` conversion) for the time-of-day half, so there is exactly one
/// implementation of each half shared with the `Decode` mapping.
fn qdatetime_of(t: UtcTimestamp) -> codec::QDateTimeUtc {
    (unix_to_jdn(t), time_ms_since_midnight_utc(t.into()))
}

/// dB signal report as WSJT-X's `ReportSent`/`ReportReceived` fields expect
/// it: signed, zero-padded to 2 digits (matches
/// `AdifProcessor::signal_report_to_rst`'s `{:+03}` — protocol notes §4
/// Status gives the worked example `"-15"`). `None` (report not yet
/// exchanged) maps to the empty string, the same "no live source yet"
/// convention `build_status` uses for other not-yet-known fields.
fn format_signal_report(r: Option<pancetta_qso::SignalReport>) -> String {
    r.map(|v| format!("{v:+03}")).unwrap_or_default()
}

/// Map a completed QSO's metadata onto the `(QSOLogged, LoggedADIF)` pair
/// (protocol notes §4 OUT — types 5 and 12), pairing an already-rendered
/// ADIF record with pancetta's own header. Pure — no I/O, no socket — so
/// field mapping is exhaustively unit-tested without a running component;
/// `adif_record` is produced by the caller via the exact same
/// `AdifProcessor::qso_to_shared_adif` → `generate_record` path used by
/// the per-QSO upload subscriber (`qso.rs`), omitting `LOCAL_ONLY_ADIF_FIELDS`
/// from the local writer's record. There is no second ADIF formatter.
///
/// Fields this task has no live source for (Comments, Name, ExchangeSent/
/// Received, ADIFPropagationMode) are emitted empty — protocol notes §4
/// marks Comments/ADIFPropagationMode as informational-only for consumers
/// and ExchangeSent/Received as contest-specific; `build_status` established
/// the same "no live source yet ⇒ empty string" convention for Status.
pub(crate) fn qso_to_msgs(
    m: &pancetta_qso::QsoMetadata,
    station_power_watts: u32,
    adif_record: String,
) -> (OutMsg, OutMsg) {
    let date_time_off = qdatetime_of(m.end_time.unwrap_or(m.start_time));
    let date_time_on = qdatetime_of(m.contact_started_at());

    let qso_logged = OutMsg::QsoLogged {
        date_time_off,
        dx_call: m.their_callsign.clone().unwrap_or_default(),
        dx_grid: m.grids.theirs.clone().unwrap_or_default(),
        // brief: TxFrequency = `frequency as u64`. `metadata.frequency` is
        // already the actual RF TX frequency (dial + audio offset) — see
        // `QsoManager::set_dial_frequency_source` in qso.rs — so no further
        // dial+offset arithmetic belongs here.
        tx_frequency: m.frequency as u64,
        mode: m.mode.clone(),
        report_sent: format_signal_report(m.reports.sent),
        report_received: format_signal_report(m.reports.received),
        tx_power: station_power_watts.to_string(),
        comments: String::new(),
        name: String::new(),
        date_time_on,
        operator_call: m.our_callsign.clone(),
        my_call: m.our_callsign.clone(),
        my_grid: m.grids.ours.clone().unwrap_or_default(),
        exchange_sent: String::new(),
        exchange_received: String::new(),
        adif_propagation_mode: String::new(),
    };

    let logged_adif = OutMsg::LoggedAdif {
        adif: format!("<adif_ver:5>3.1.0\n<programid:8>pancetta\n<EOH>\n{adif_record}"),
    };

    (qso_logged, logged_adif)
}

/// Multicast socket options to apply when the destination is a multicast
/// group. `None` when `dest` is unicast — no socket options are needed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MulticastOptions {
    /// `IP_MULTICAST_TTL` to set (GridTracker uses 3; config default 3).
    pub(crate) ttl: u32,
    /// `IP_MULTICAST_IF` to set, when `multicast_interface` is configured.
    /// `None` leaves the OS default outgoing interface (WSJT-X's classic
    /// loopback-only cross-host failure mode — protocol notes §1).
    pub(crate) interface: Option<Ipv4Addr>,
}

/// Detect whether `dest` is a multicast destination and, if so, derive the
/// socket options `open_socket` must apply (protocol notes §1/§6: TTL ≥ 1,
/// `IP_MULTICAST_IF` set to the LAN NIC for cross-host reach). Pure and
/// side-effect-free — no socket is touched — so this is unit-tested without
/// an actual send.
pub(crate) fn multicast_options(
    dest: &SocketAddr,
    cfg: &WsjtxUdpConfig,
) -> Option<MulticastOptions> {
    let SocketAddr::V4(v4) = dest else {
        // IPv6 multicast destinations are out of scope for v1 (design spec
        // non-goals: "IPv6"); treat as non-multicast (no socket options).
        return None;
    };
    if !v4.ip().is_multicast() {
        return None;
    }
    let interface = if cfg.multicast_interface.is_empty() {
        None
    } else {
        cfg.multicast_interface.parse::<Ipv4Addr>().ok()
    };
    Some(MulticastOptions {
        ttl: cfg.multicast_ttl,
        interface,
    })
}

/// Whether `dest` is a multicast destination, for gating purposes. Deliberately
/// broader than [`multicast_options`]'s IPv4-only scope (that function derives
/// *socket options*, which v1 only ever applies to IPv4 — design spec
/// non-goals: "IPv6"): here an IPv6 multicast destination must still be
/// treated as multicast so [`request_allowed`] routes it through the
/// allowlist check rather than falling through to the (never-true) unicast
/// host-equality branch. Fail-closed: when in doubt, this leans toward
/// "multicast" (the stricter, allowlist-gated path), never toward "unicast"
/// (the looser, single-peer path).
fn is_multicast_dest(dest: &SocketAddr) -> bool {
    match dest {
        SocketAddr::V4(v4) => v4.ip().is_multicast(),
        SocketAddr::V6(v6) => v6.ip().is_multicast(),
    }
}

/// Fail-closed source gate for every inbound WSJT-X UDP request
/// (Reply/HaltTx/Replay/...) — design spec's gates 1 ("master switch") and 3
/// ("source filtering"), ANDed. `RequestState::admit` then applies port pins.
/// Pure and side-effect-free (no I/O, no
/// atomics) so it is exhaustively unit-tested in isolation; the inbound-poll
/// arm of `start_wsjtx_udp_component`'s select loop is the only caller and
/// checks this before dispatching anything.
///
/// - `accept_udp_requests == false` ⇒ always refuse (repo invariant: the
///   armed-TX gate — and every gate feeding it — fails CLOSED; this is gate
///   1, the master switch, and is checked first so every other branch below
///   is unreachable while it's off).
/// - `dest` unicast ⇒ allow only when `src` is exactly the configured
///   destination host (the only peer that could plausibly be the companion
///   app WSJT-X-role datagrams are being sent to).
/// - `dest` multicast ⇒ allow only when `src` is in `allowed_request_hosts`.
///   An empty allowlist refuses every request (never defaults to allowing
///   "everyone on the multicast group") — the operator must opt a host in
///   explicitly.
pub(crate) fn request_allowed(cfg: &WsjtxUdpConfig, src: IpAddr, dest: &SocketAddr) -> bool {
    if !cfg.accept_udp_requests {
        return false;
    }
    if is_multicast_dest(dest) {
        cfg.allowed_request_hosts
            .iter()
            .any(|host| host.parse::<IpAddr>().map(|ip| ip == src).unwrap_or(false))
    } else {
        src == dest.ip()
    }
}

/// Task-local admission state. Id targeting is checked before calling `admit`.
#[derive(Default)]
struct RequestState {
    peers: HashMap<IpAddr, SocketAddr>,
    last_replay: Option<Instant>,
}

impl RequestState {
    fn admit(
        &mut self,
        cfg: &WsjtxUdpConfig,
        from: SocketAddr,
        dest: &SocketAddr,
        msg: &InMsg,
    ) -> bool {
        if !request_allowed(cfg, from.ip(), dest) {
            return false;
        }
        if matches!(msg, InMsg::Heartbeat { .. }) {
            self.peers.insert(from.ip(), from);
            return true;
        }
        *self.peers.entry(from.ip()).or_insert(from) == from
    }

    /// Charge before attempting any sends, including empty or failed bursts.
    fn replay_allowed(&mut self, now: Instant) -> bool {
        if self
            .last_replay
            .is_some_and(|last| now.saturating_duration_since(last) < REPLAY_MIN_INTERVAL)
        {
            return false;
        }
        self.last_replay = Some(now);
        true
    }
}

/// Short label for an inbound message type, for diagnostic/debug text.
/// `Other` includes the raw numeric type id since there's no name for it.
fn msg_type_label(msg: &InMsg) -> String {
    match msg {
        InMsg::Heartbeat { .. } => "Heartbeat".to_string(),
        InMsg::Status { .. } => "Status".to_string(),
        InMsg::Decode { .. } => "Decode".to_string(),
        InMsg::Clear { .. } => "Clear".to_string(),
        InMsg::Reply { .. } => "Reply".to_string(),
        InMsg::Close => "Close".to_string(),
        InMsg::Replay => "Replay".to_string(),
        InMsg::HaltTx { .. } => "HaltTx".to_string(),
        InMsg::Other(t) => format!("Other({t})"),
    }
}

/// Send a `DiagnosticEvent` to the TUI's retained Diagnostics overlay
/// (Shift+D) with `target: "remote.wsjtx"` — the audit trail the design spec
/// requires for every honored *and* every refused inbound request. Mirrors
/// `tx.rs`'s `emit_diagnostic` (same message shape, same best-effort "never
/// blocks/fails the caller" contract); this component has its own copy
/// because it's the only one that needs `target: "remote.wsjtx"` and there's
/// no shared coordinator-wide helper to call instead.
async fn emit_diagnostic(message_bus: &MessageBus, level: DiagnosticLevel, text: String) {
    let msg = ComponentMessage::new(
        ComponentId::WsjtxUdp,
        ComponentId::Tui,
        MessageType::DiagnosticEvent {
            target: "remote.wsjtx",
            level,
            text,
            qso_id: None,
            callsign: None,
        },
        Instant::now(),
    );
    if let Err(e) = message_bus.send_message(msg).await {
        debug!("WSJT-X UDP: DiagnosticEvent relay failed (no TUI?): {e}");
    }
}

/// Open the WSJT-X-role UDP socket: bind an ephemeral local port, apply
/// multicast options when the configured destination is a multicast group,
/// and set non-blocking so the tokio-wrapped socket can be polled in the
/// component's select loop (protocol notes §1: one socket, both send and
/// `recv_from`, no `connect()` — multicast destinations aren't reply
/// sources). Unicast binds the routed local IPv4 address, with no wildcard
/// fallback if route discovery fails. Multicast retains its wildcard bind.
pub(crate) fn open_socket(cfg: &WsjtxUdpConfig) -> Result<tokio::net::UdpSocket> {
    open_socket_with_resolver(cfg, routed_local_ipv4)
}

fn routed_local_ipv4(dest: SocketAddr) -> Result<Ipv4Addr> {
    let probe = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    probe.connect(dest)?;
    match probe.local_addr()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Ok(ip),
        _ => anyhow::bail!("route did not select a local IPv4 address"),
    }
}

fn open_socket_with_resolver(
    cfg: &WsjtxUdpConfig,
    resolve: impl FnOnce(SocketAddr) -> Result<Ipv4Addr>,
) -> Result<tokio::net::UdpSocket> {
    let dest: SocketAddr = cfg
        .destination
        .parse()
        .with_context(|| format!("invalid wsjtx_udp destination: {}", cfg.destination))?;

    // `set_multicast_if_v4` isn't exposed by `std::net::UdpSocket` — only by
    // socket2's `Socket` wrapper — so the socket is built with socket2 and
    // converted to `std::net::UdpSocket` (then to tokio's) once configured.
    let socket = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )
    .context("failed to create wsjtx_udp UDP socket")?;
    anyhow::ensure!(dest.is_ipv4(), "wsjtx_udp requires an IPv4 destination");
    let local = if is_multicast_dest(&dest) {
        Ipv4Addr::UNSPECIFIED
    } else {
        let ip = resolve(dest).context("failed to discover wsjtx_udp unicast route")?;
        anyhow::ensure!(
            !ip.is_unspecified(),
            "wsjtx_udp route selected wildcard address"
        );
        ip
    };
    let bind_addr = SocketAddr::from((local, 0));
    socket
        .bind(&bind_addr.into())
        .context("failed to bind wsjtx_udp UDP socket")?;

    if let Some(opts) = multicast_options(&dest, cfg) {
        socket
            .set_multicast_ttl_v4(opts.ttl)
            .context("failed to set wsjtx_udp multicast TTL")?;
        if let Some(iface) = opts.interface {
            socket
                .set_multicast_if_v4(&iface)
                .context("failed to set wsjtx_udp multicast interface")?;
        }
    }

    socket
        .set_nonblocking(true)
        .context("failed to set wsjtx_udp socket non-blocking")?;

    let std_socket: std::net::UdpSocket = socket.into();
    tokio::net::UdpSocket::from_std(std_socket).context("failed to wrap wsjtx_udp socket for tokio")
}

#[cfg(test)]
mod socket_tests {
    use super::*;

    #[test]
    fn multicast_destination_detected_and_options_derived() {
        let dest: SocketAddr = "224.0.0.73:2237".parse().unwrap();
        let cfg = WsjtxUdpConfig {
            multicast_interface: "192.168.1.5".to_string(),
            multicast_ttl: 3,
            ..WsjtxUdpConfig::default()
        };
        let opts = multicast_options(&dest, &cfg).expect("224.0.0.73 is multicast");
        assert_eq!(opts.ttl, 3);
        assert_eq!(opts.interface, Some(Ipv4Addr::new(192, 168, 1, 5)));
    }

    #[test]
    fn multicast_with_empty_interface_leaves_interface_unset() {
        let dest: SocketAddr = "239.255.0.1:2237".parse().unwrap();
        let cfg = WsjtxUdpConfig::default(); // multicast_interface = ""
        let opts = multicast_options(&dest, &cfg).expect("239.255.0.1 is multicast");
        assert_eq!(opts.interface, None);
        assert_eq!(opts.ttl, cfg.multicast_ttl);
    }

    #[test]
    fn unicast_destination_has_no_multicast_options() {
        let dest: SocketAddr = "127.0.0.1:2237".parse().unwrap();
        let cfg = WsjtxUdpConfig::default();
        assert_eq!(multicast_options(&dest, &cfg), None);

        let dest: SocketAddr = "192.168.1.20:2237".parse().unwrap();
        assert_eq!(multicast_options(&dest, &cfg), None);
    }

    #[tokio::test]
    async fn unicast_socket_binds_routed_local_address() {
        let cfg = WsjtxUdpConfig {
            destination: "127.0.0.1:2237".into(),
            accept_udp_requests: true,
            ..Default::default()
        };
        let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
        probe.connect(&cfg.destination).unwrap();
        let socket = open_socket(&cfg).unwrap();
        assert_eq!(
            socket.local_addr().unwrap().ip(),
            probe.local_addr().unwrap().ip()
        );
        assert_ne!(socket.local_addr().unwrap().port(), 0);
        assert!(
            socket.peer_addr().is_err(),
            "production socket stays unconnected"
        );
    }

    #[tokio::test]
    async fn unicast_route_failure_returns_error() {
        let cfg = WsjtxUdpConfig::default();
        let error = open_socket_with_resolver(&cfg, |_| anyhow::bail!("injected route failure"))
            .unwrap_err();
        assert!(format!("{error:#}").contains("injected route failure"));
    }

    #[tokio::test]
    async fn open_socket_binds_ephemeral_port_for_unicast_destination() {
        let cfg = WsjtxUdpConfig {
            destination: "127.0.0.1:2237".to_string(),
            ..WsjtxUdpConfig::default()
        };
        let socket = open_socket(&cfg).expect("unicast open_socket should succeed");
        // Ephemeral bind: local port is nonzero and not the destination port
        // (we never bind 2237 ourselves — protocol notes §1).
        assert_ne!(socket.local_addr().unwrap().port(), 0);
    }

    #[tokio::test]
    async fn open_socket_applies_multicast_options_without_sending() {
        let cfg = WsjtxUdpConfig {
            destination: "224.0.0.73:2237".to_string(),
            multicast_ttl: 3,
            ..WsjtxUdpConfig::default()
        };
        // No actual datagram is sent — this only exercises socket-option
        // setup (set_multicast_ttl_v4 / set_nonblocking) on a real bound
        // socket, confirming it doesn't error for a multicast destination.
        let socket = open_socket(&cfg).expect("multicast open_socket should succeed");
        assert!(socket.local_addr().unwrap().ip().is_unspecified());
        assert_eq!(socket.multicast_ttl_v4().unwrap(), 3);
        assert_ne!(socket.local_addr().unwrap().port(), 0);
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    fn heartbeat() -> InMsg {
        InMsg::Heartbeat {
            max_schema: 3,
            version: String::new(),
            revision: String::new(),
        }
    }

    #[test]
    fn peer_pin_bootstrap_refresh_and_refusal() {
        let cfg = WsjtxUdpConfig {
            accept_udp_requests: true,
            ..Default::default()
        };
        let dest = "127.0.0.1:2237".parse().unwrap();
        let a = "127.0.0.1:4000".parse().unwrap();
        let b = "127.0.0.1:4001".parse().unwrap();
        let mut state = RequestState::default();
        assert!(state.admit(&cfg, a, &dest, &InMsg::Replay));
        assert!(state.admit(&cfg, a, &dest, &InMsg::Replay));
        for msg in [
            InMsg::Replay,
            InMsg::Clear { window: None },
            InMsg::Close,
            InMsg::Reply {
                time_ms: 0,
                snr: 0,
                delta_time: 0.0,
                delta_freq: 0,
                mode: "~".into(),
                message: "CQ W1AW FN31".into(),
                low_confidence: false,
                modifiers: 0,
            },
            InMsg::HaltTx {
                auto_tx_only: false,
            },
        ] {
            assert!(!state.admit(&cfg, b, &dest, &msg));
            assert_eq!(state.peers[&a.ip()], a);
        }
        assert!(state.admit(&cfg, b, &dest, &heartbeat()));
        assert!(!state.admit(&cfg, a, &dest, &InMsg::Replay));
        assert!(state.admit(&cfg, b, &dest, &InMsg::Replay));
    }

    #[test]
    fn refused_sources_never_change_pins() {
        let mut cfg = WsjtxUdpConfig::default();
        let dest = "127.0.0.1:2237".parse().unwrap();
        let a = "127.0.0.1:4000".parse().unwrap();
        let mut state = RequestState::default();
        assert!(!state.admit(&cfg, a, &dest, &heartbeat()));
        cfg.accept_udp_requests = true;
        assert!(!state.admit(&cfg, "127.0.0.2:4000".parse().unwrap(), &dest, &heartbeat()));
        let multicast = "224.0.0.73:2237".parse().unwrap();
        assert!(!state.admit(&cfg, a, &multicast, &heartbeat()));
        assert!(state.peers.is_empty());
        cfg.allowed_request_hosts.push("127.0.0.1".into());
        assert!(state.admit(&cfg, a, &multicast, &heartbeat()));
        assert_eq!(state.peers.len(), 1);
    }

    #[test]
    fn request_gate_is_fail_closed() {
        let mut cfg = WsjtxUdpConfig::default();
        let dest: SocketAddr = "192.168.1.20:2237".parse().unwrap();
        let peer: IpAddr = "192.168.1.20".parse().unwrap();
        let stranger: IpAddr = "192.168.1.99".parse().unwrap();
        assert!(!request_allowed(&cfg, peer, &dest)); // master off
        cfg.accept_udp_requests = true;
        assert!(request_allowed(&cfg, peer, &dest)); // unicast: peer == dest host
        assert!(!request_allowed(&cfg, stranger, &dest));
        let mcast: SocketAddr = "224.0.0.73:2237".parse().unwrap();
        assert!(!request_allowed(&cfg, peer, &mcast)); // multicast + empty allowlist ⇒ refuse
        cfg.allowed_request_hosts = vec!["192.168.1.20".into()];
        assert!(request_allowed(&cfg, peer, &mcast));
    }

    #[test]
    fn unicast_stranger_is_refused_even_with_master_on() {
        let cfg = WsjtxUdpConfig {
            accept_udp_requests: true,
            ..Default::default()
        };
        let dest: SocketAddr = "192.168.1.20:2237".parse().unwrap();
        let stranger: IpAddr = "10.0.0.1".parse().unwrap();
        assert!(!request_allowed(&cfg, stranger, &dest));
    }

    #[test]
    fn multicast_allowlist_only_admits_listed_hosts() {
        let mut cfg = WsjtxUdpConfig {
            accept_udp_requests: true,
            allowed_request_hosts: vec!["192.168.1.20".into()],
            ..WsjtxUdpConfig::default()
        };
        let mcast: SocketAddr = "224.0.0.73:2237".parse().unwrap();
        let listed: IpAddr = "192.168.1.20".parse().unwrap();
        let unlisted: IpAddr = "192.168.1.21".parse().unwrap();
        assert!(request_allowed(&cfg, listed, &mcast));
        assert!(!request_allowed(&cfg, unlisted, &mcast));
        // A malformed allowlist entry must not panic or accidentally match.
        cfg.allowed_request_hosts = vec!["not-an-ip".into()];
        assert!(!request_allowed(&cfg, listed, &mcast));
    }
}

#[cfg(test)]
mod status_tests {
    use super::*;
    use pancetta_core::TxPolicy;

    fn snapshot(tx_enabled: bool) -> StatusSnapshot {
        StatusSnapshot {
            dial_frequency_hz: 14_074_000,
            mode: "FT8",
            tx_df_hz: 1500,
            tx_enabled,
            transmitting: false,
            decoding: true,
            contact: ContactStatus::default(),
        }
    }

    fn ids() -> StationIds {
        StationIds {
            de_call: "K5ARH".to_string(),
            de_grid: "EM12".to_string(),
        }
    }

    #[test]
    fn maps_dial_mode_txdf_de_call_de_grid() {
        let status = build_status(&snapshot(true), &ids());
        let OutMsg::Status {
            dial_frequency,
            mode,
            tx_df,
            de_call,
            de_grid,
            ..
        } = status
        else {
            panic!("expected OutMsg::Status");
        };
        assert_eq!(dial_frequency, 14_074_000);
        assert_eq!(mode, "FT8");
        assert_eq!(tx_df, 1500);
        assert_eq!(de_call, "K5ARH");
        assert_eq!(de_grid, "EM12");
    }

    #[test]
    fn tx_enabled_true_for_full_and_respond_only() {
        for policy in [TxPolicy::Full, TxPolicy::RespondOnly] {
            let s = StatusSnapshot {
                tx_enabled: policy.allows_any_tx(),
                ..snapshot(false)
            };
            let OutMsg::Status { tx_enabled, .. } = build_status(&s, &ids()) else {
                panic!("expected OutMsg::Status");
            };
            assert!(tx_enabled, "{policy:?} should map to TxEnabled=true");
        }
    }

    #[test]
    fn tx_enabled_false_for_disabled_policy() {
        let s = StatusSnapshot {
            tx_enabled: TxPolicy::Disabled.allows_any_tx(),
            ..snapshot(true)
        };
        let OutMsg::Status { tx_enabled, .. } = build_status(&s, &ids()) else {
            panic!("expected OutMsg::Status");
        };
        assert!(!tx_enabled);
    }

    #[test]
    fn unset_strings_are_null_i_e_empty() {
        let status = build_status(&snapshot(true), &ids());
        let OutMsg::Status {
            dx_call,
            report,
            dx_grid,
            sub_mode,
            tx_message,
            ..
        } = status
        else {
            panic!("expected OutMsg::Status");
        };
        assert_eq!(dx_call, "");
        assert_eq!(report, "");
        assert_eq!(dx_grid, "");
        assert_eq!(sub_mode, "");
        assert_eq!(tx_message, "");
    }

    #[test]
    fn status_period_and_ordinary_operation_values() {
        let status = build_status(&snapshot(true), &ids());
        let OutMsg::Status {
            frequency_tolerance,
            tr_period,
            ..
        } = status
        else {
            panic!("expected OutMsg::Status");
        };
        assert_eq!(frequency_tolerance, u32::MAX);
        assert_eq!(tr_period, 15);
        for (mode, expected) in [("FT8", 15), ("FT4", 7), ("FT2", u32::MAX)] {
            let mut s = snapshot(false);
            s.mode = mode;
            let OutMsg::Status {
                tr_period,
                special_operation_mode,
                ..
            } = build_status(&s, &ids())
            else {
                panic!()
            };
            assert_eq!(tr_period, expected);
            assert_eq!(special_operation_mode, 0);
        }
    }

    #[test]
    fn special_operation_mode_is_always_zero() {
        let status = build_status(&snapshot(true), &ids());
        let OutMsg::Status {
            special_operation_mode,
            ..
        } = status
        else {
            panic!("expected OutMsg::Status");
        };
        assert_eq!(special_operation_mode, 0);
    }
}

#[cfg(test)]
mod decode_tests {
    use super::*;
    use pancetta_config::OperatingMode;
    use pancetta_ft8::{DecodedMessage, Ft8Message};

    /// Build a `DecodedMessage` fixture with explicit `text`/`timestamp`
    /// overrides (the constructor derives `text` from an empty `Ft8Message`
    /// and stamps `timestamp = SystemTime::now()`, neither of which is
    /// deterministic enough for these tests).
    fn decoded(
        snr_db: f32,
        frequency_offset: f64,
        time_offset: f64,
        text: &str,
        timestamp: SystemTime,
    ) -> DecodedMessage {
        let mut d = DecodedMessage::new(
            Ft8Message::default(),
            snr_db,
            1.0,
            frequency_offset,
            time_offset,
        );
        d.text = text.to_string();
        d.timestamp = timestamp;
        d
    }

    fn known_timestamp() -> SystemTime {
        // 2026-07-15 12:34:56.789 UTC — mid-day, non-trivial ms remainder,
        // so both the seconds and sub-second parts of `time_ms_since_
        // midnight_utc` are exercised.
        UtcTimestamp::from_ymd_hms(2026, 7, 15, 12, 34, 56)
            .unwrap()
            .checked_add(SignedDuration::from_millis(789))
            .unwrap()
            .into()
    }

    #[test]
    fn ft8_mode_emits_decode_with_tilde_glyph_and_text() {
        let mut d = decoded(-5.0, 1302.0, 0.7, "CQ K1ABC FN42", known_timestamp());
        d.stamp_decode_origin(0);
        let out = decode_to_msg(&d, OperatingMode::Ft8).expect("FT8 mode must emit a Decode");
        let OutMsg::Decode {
            new,
            mode,
            message,
            delta_time,
            low_confidence,
            off_air,
            ..
        } = out
        else {
            panic!("expected OutMsg::Decode");
        };
        assert!(new, "live decodes must be New=true");
        assert_eq!(
            mode, "~",
            "protocol notes §8: only \"~\" is byte-verified for FT8"
        );
        assert_eq!(message, "CQ K1ABC FN42");
        assert!((delta_time - 0.2).abs() < 1e-9);
        assert!(!low_confidence);
        assert!(!off_air);
    }

    #[test]
    fn ft4_mode_emits_decode_with_plus_glyph_and_text() {
        let d = decoded(-5.0, 1302.0, 0.2, "CQ K1ABC FN42", known_timestamp());
        // FT4 follows the published glyph; FT2 remains unsupported.
        let OutMsg::Decode {
            mode,
            message,
            time_ms,
            snr,
            delta_time,
            delta_freq,
            new,
            ..
        } = decode_to_msg(&d, OperatingMode::Ft4).expect("FT4 Decode")
        else {
            panic!()
        };
        assert_eq!((mode.as_str(), message.as_str()), ("+", "CQ K1ABC FN42"));
        assert_eq!((time_ms, snr, delta_freq), (45_296_789, -5, 1302));
        assert_eq!(delta_time, 0.2);
        assert!(new);
        assert!(decode_to_msg(&d, OperatingMode::Ft2).is_none());
    }

    #[test]
    fn snr_rounds_to_nearest_i32() {
        let cases: [(f32, i32); 4] = [(-4.6, -5), (13.4, 13), (2.5, 3), (-2.5, -3)];
        for (snr_db, expected) in cases {
            let d = decoded(snr_db, 0.0, 0.0, "x", known_timestamp());
            let OutMsg::Decode { snr, .. } = decode_to_msg(&d, OperatingMode::Ft8).unwrap() else {
                panic!("expected OutMsg::Decode");
            };
            assert_eq!(snr, expected, "snr_db {snr_db} should round to {expected}");
        }
    }

    #[test]
    fn time_ms_is_milliseconds_since_utc_midnight() {
        let d = decoded(0.0, 0.0, 0.0, "x", known_timestamp());
        let OutMsg::Decode { time_ms, .. } = decode_to_msg(&d, OperatingMode::Ft8).unwrap() else {
            panic!("expected OutMsg::Decode");
        };
        // 12:34:56.789 UTC -> ((12*3600 + 34*60 + 56) * 1000) + 789
        assert_eq!(time_ms, 45_296_789);
    }

    #[test]
    fn delta_freq_truncates_frequency_offset_to_u32() {
        let d = decoded(0.0, 1302.9, 0.0, "x", known_timestamp());
        let OutMsg::Decode { delta_freq, .. } = decode_to_msg(&d, OperatingMode::Ft8).unwrap()
        else {
            panic!("expected OutMsg::Decode");
        };
        assert_eq!(delta_freq, 1302);
    }

    #[test]
    fn stored_key_matches_the_decode_it_was_built_from() {
        let mut d = decoded(-5.0, 1302.0, 0.2, "CQ K1ABC FN42", known_timestamp());
        d.slot_parity = Some(pancetta_core::slot::SlotParity::Odd);
        let out = decode_to_msg(&d, OperatingMode::Ft8).unwrap();
        let key = stored_key(&out, d.slot_parity).expect("Decode variant must yield a StoredKey");
        let OutMsg::Decode {
            time_ms,
            delta_freq,
            message,
            ..
        } = &out
        else {
            unreachable!()
        };
        assert_eq!(key.time_ms, *time_ms);
        assert_eq!(key.delta_freq, *delta_freq);
        assert_eq!(&key.message, message);
        // The decoder's own slot_parity is carried through verbatim, not
        // re-derived from time_ms.
        assert_eq!(key.slot_parity, d.slot_parity);
    }

    #[test]
    fn stored_key_carries_none_slot_parity_when_the_decoded_message_has_none() {
        let d = decoded(-5.0, 1302.0, 0.2, "CQ K1ABC FN42", known_timestamp());
        assert_eq!(d.slot_parity, None);
        let out = decode_to_msg(&d, OperatingMode::Ft8).unwrap();
        let key = stored_key(&out, d.slot_parity).expect("Decode variant must yield a StoredKey");
        assert_eq!(key.slot_parity, None);
    }

    #[test]
    fn stored_key_is_none_for_non_decode_messages() {
        assert!(stored_key(&OutMsg::Clear, None).is_none());
    }

    #[test]
    fn slot_parity_flows_unchanged_from_decoded_message_through_ring_to_reply_to_call() {
        // End-to-end: a DecodedMessage carrying the decoder's authoritative
        // slot_parity (Odd here, deliberately NOT matching what a raw
        // time_ms re-derivation would produce for this timestamp) is mapped
        // to a wire Decode, keyed into the retention ring, and a matching
        // Reply(4) must yield exactly that stored parity — never a
        // re-derivation from time_ms.
        let mut d = decoded(-5.0, 1302.0, 0.2, "CQ K1ABC FN42", known_timestamp());
        d.slot_parity = Some(pancetta_core::slot::SlotParity::Odd);
        let out = decode_to_msg(&d, OperatingMode::Ft8).unwrap();
        let key = stored_key(&out, d.slot_parity).expect("Decode variant must yield a StoredKey");
        let mut ring: VecDeque<(OutMsg, StoredKey)> = VecDeque::new();
        let (time_ms, delta_freq, message) = (key.time_ms, key.delta_freq, key.message.clone());
        push_decode_ring(&mut ring, (out, key), DECODE_RING_CAPACITY);

        let reply = InMsg::Reply {
            time_ms,
            snr: 0,
            delta_time: 0.0,
            delta_freq,
            mode: "~".to_string(),
            message,
            low_confidence: false,
            modifiers: 0,
        };
        let intent = reply_to_call(&reply, &ring).expect("Reply must match the retained decode");
        assert_eq!(intent.dx_parity, Some(pancetta_core::slot::SlotParity::Odd));
    }

    /// Same regression as `app.rs::get_selected_station` (2026-07-25 on-air
    /// bug: a station decoded at 2846.9 Hz got silently truncated to 2500 Hz,
    /// which then broke the QSO engine's frequency-relevance gate). This
    /// path shares the identical `.clamp(200, 2500)` call (per its own doc
    /// comment, "exactly like the TUI CallStation path") so it carries the
    /// same bug. The real modulator ceiling is
    /// `pancetta_ft8::modulator::MAX_FREQUENCY_DEVIATION` = 3100 Hz, not
    /// 2500 — the doc comments citing "MAX_FREQUENCY_DEVIATION = 2500 Hz"
    /// were simply wrong.
    #[test]
    fn reply_to_call_high_passband_frequency_not_truncated() {
        let mut ring: VecDeque<(OutMsg, StoredKey)> = VecDeque::new();
        let key = StoredKey {
            time_ms: 12_345,
            delta_freq: 2847,
            message: "CQ OM5NU JN98".to_string(),
            slot_parity: None,
        };
        push_decode_ring(
            &mut ring,
            (OutMsg::Clear, key.clone()),
            DECODE_RING_CAPACITY,
        );

        let reply = InMsg::Reply {
            time_ms: key.time_ms,
            snr: 0,
            delta_time: 0.0,
            delta_freq: key.delta_freq,
            mode: "~".to_string(),
            message: key.message.clone(),
            low_confidence: false,
            modifiers: 0,
        };
        let intent = reply_to_call(&reply, &ring).expect("Reply must match the retained decode");
        assert_eq!(
            intent.frequency_hz, 2847,
            "a real 2846.9 Hz (rounded 2847) decode must not be truncated down to 2500 Hz"
        );
    }

    #[test]
    fn push_decode_ring_evicts_oldest_past_capacity() {
        let mut ring: VecDeque<(OutMsg, StoredKey)> = VecDeque::new();
        for i in 0..5u32 {
            let entry = (
                OutMsg::Clear,
                StoredKey {
                    time_ms: i,
                    delta_freq: 0,
                    message: i.to_string(),
                    slot_parity: None,
                },
            );
            push_decode_ring(&mut ring, entry, 3);
        }
        assert_eq!(ring.len(), 3);
        let kept: Vec<u32> = ring.iter().map(|(_, k)| k.time_ms).collect();
        assert_eq!(
            kept,
            vec![2, 3, 4],
            "oldest entries evicted, insertion order preserved"
        );
    }

    #[test]
    fn push_decode_ring_caps_at_the_real_500_entry_capacity() {
        let mut ring: VecDeque<(OutMsg, StoredKey)> = VecDeque::new();
        for i in 0..(DECODE_RING_CAPACITY as u32 + 10) {
            let entry = (
                OutMsg::Clear,
                StoredKey {
                    time_ms: i,
                    delta_freq: 0,
                    message: String::new(),
                    slot_parity: None,
                },
            );
            push_decode_ring(&mut ring, entry, DECODE_RING_CAPACITY);
        }
        assert_eq!(ring.len(), DECODE_RING_CAPACITY);
    }

    #[test]
    fn band_changed_none_when_same_mhz_bucket() {
        // 14.074 MHz and 14.078 MHz are both bucket 14.
        assert_eq!(band_changed(14_078_000, Some(14)), None);
    }

    #[test]
    fn band_changed_some_when_mhz_bucket_differs() {
        // 14.074 MHz (bucket 14) -> 7.074 MHz (bucket 7).
        assert_eq!(band_changed(7_074_000, Some(14)), Some(7));
    }

    #[test]
    fn band_changed_some_on_first_sample_with_no_prior_band() {
        assert_eq!(band_changed(14_074_000, None), Some(14));
    }

    /// PAN-67 review round 5 (folded into PAN-69): a decode captured on the
    /// OLD band before a switch must not be treated as belonging to the
    /// current band just because it arrives after the switch. PAN-69
    /// unified this onto the shared coordinator predicate — assertions are
    /// dial Hz now, not MHz buckets.
    #[test]
    fn is_stale_band_decode_true_when_captured_band_differs_from_current() {
        assert!(crate::coordinator::is_stale_band_decode(
            Some(7_074_000),
            14_074_000
        ));
    }

    #[test]
    fn is_stale_band_decode_false_when_captured_band_matches_current() {
        assert!(!crate::coordinator::is_stale_band_decode(
            Some(14_074_000),
            14_074_000
        ));
    }

    #[test]
    fn is_stale_band_decode_false_when_captured_is_unknown() {
        assert!(!crate::coordinator::is_stale_band_decode(None, 14_074_000));
        assert!(!crate::coordinator::is_stale_band_decode(
            Some(0),
            14_074_000
        ));
    }

    #[test]
    fn is_stale_band_decode_false_when_current_band_is_unknown() {
        assert!(!crate::coordinator::is_stale_band_decode(
            Some(7_074_000),
            0
        ));
    }

    #[test]
    fn is_stale_band_decode_false_for_intra_10m_mhz_bucket_crossing() {
        // 28.5 -> 29.5 MHz is still Band10m (28.0-29.7 MHz). The old
        // MHz-bucket predicate returned TRUE here and dropped a valid
        // decode after an intra-band retune.
        assert!(!crate::coordinator::is_stale_band_decode(
            Some(28_500_000),
            29_500_000
        ));
    }

    #[test]
    fn is_stale_band_decode_false_when_live_dial_unknown() {
        // Old signature had Option<u64> current_band (None = no sample);
        // the unified predicate's equivalent unknown is live dial 0.
        assert!(!crate::coordinator::is_stale_band_decode(
            Some(7_074_000),
            0
        ));
    }

    #[test]
    fn as_replay_forces_new_false_and_keeps_other_fields() {
        let d = decoded(-5.0, 1302.0, 0.2, "CQ K1ABC FN42", known_timestamp());
        let live = decode_to_msg(&d, OperatingMode::Ft8).unwrap();
        let replay = as_replay(&live).expect("Decode variant must replay");
        let OutMsg::Decode {
            new: live_new,
            message: live_message,
            ..
        } = &live
        else {
            unreachable!()
        };
        let OutMsg::Decode {
            new: replay_new,
            message: replay_message,
            ..
        } = &replay
        else {
            unreachable!()
        };
        assert!(*live_new);
        assert!(!*replay_new, "Replay(7) responses must carry New=false");
        assert_eq!(live_message, replay_message);
    }

    #[test]
    fn as_replay_is_none_for_non_decode_messages() {
        assert!(as_replay(&OutMsg::Clear).is_none());
    }
}

#[cfg(test)]
mod qso_logged_tests {
    use super::*;
    use pancetta_qso::{GridSquares, QsoMetadata, SignalReports};

    /// Fixture matching the pattern used elsewhere in the coordinator
    /// (`qso.rs`'s `metadata_with_call`): every `QsoMetadata` field named
    /// explicitly so new fields fail to compile here instead of silently
    /// defaulting.
    pub(super) fn metadata() -> QsoMetadata {
        let start = UtcTimestamp::from_ymd_hms(2020, 10, 30, 12, 34, 40).unwrap();
        let end = UtcTimestamp::from_ymd_hms(2020, 10, 30, 12, 34, 56)
            .unwrap()
            .checked_add(SignedDuration::from_millis(789))
            .unwrap();
        QsoMetadata {
            cq_modifier: None,
            qso_id: pancetta_qso::QsoId::new_v4(),
            our_callsign: "K5ARH".to_string(),
            their_callsign: Some("K1ABC".to_string()),
            frequency: 14_074_200.4,
            completed_rf_frequency_hz: None,
            mode: "FT8".to_string(),
            first_answer_at: None,
            start_time: start,
            end_time: Some(end),
            reports: SignalReports {
                sent: Some(-10),
                received: Some(-8),
            },
            grids: GridSquares {
                ours: Some("EM12".to_string()),
                theirs: Some("FN42".to_string()),
            },
            their_state: None,
            contest_info: None,
            tags: std::collections::HashMap::new(),
            adif_field_types: std::collections::HashMap::new(),
            notes: None,
            tx_parity: None,
            initiated_by: Default::default(),
            role: Default::default(),
            call_count: 0,
            first_call_at: None,
            last_call_at: None,
            progressed_this_cycle: false,
            stall_cycles: 0,
            last_known_good_offset_hz: None,
            advance_generation: 0,
            pre_switch_offset: None,
            hound: false,
            partner_freq: None,
            pending_freq_drift: None,
            hound_qsyed: false,
            fox: false,
            remote_origin: false,
            remote_client_key_id: None,
            tx_parity_provisional: false,
        }
    }

    #[test]
    fn unix_to_jdn_matches_the_protocol_notes_golden_date() {
        // Protocol notes §3: "Example: JDN 2459153 = 2020-10-30".
        let d = UtcTimestamp::from_ymd_hms(2020, 10, 30, 0, 0, 0).unwrap();
        assert_eq!(unix_to_jdn(d), 2_459_153);
    }

    #[test]
    fn unix_to_jdn_is_stable_across_times_of_day() {
        // The JDN is a pure calendar-date value; time-of-day must not shift it.
        let midnight = UtcTimestamp::from_ymd_hms(2020, 10, 30, 0, 0, 0).unwrap();
        let noon = UtcTimestamp::from_ymd_hms(2020, 10, 30, 12, 0, 0).unwrap();
        let just_before_midnight = UtcTimestamp::from_ymd_hms(2020, 10, 30, 23, 59, 59).unwrap();
        assert_eq!(unix_to_jdn(midnight), 2_459_153);
        assert_eq!(unix_to_jdn(noon), 2_459_153);
        assert_eq!(unix_to_jdn(just_before_midnight), 2_459_153);
    }

    #[test]
    fn qso_to_msgs_uses_first_answer_time() {
        let mut m = metadata();
        m.first_answer_at = Some(m.start_time + SignedDuration::from_secs(5));
        let (logged, _) = qso_to_msgs(&m, 100, String::new());
        let OutMsg::QsoLogged {
            date_time_on,
            date_time_off,
            ..
        } = logged
        else {
            panic!("expected OutMsg::QsoLogged");
        };
        assert_eq!(date_time_on, qdatetime_of(m.first_answer_at.unwrap()));
        assert_eq!(date_time_off, qdatetime_of(m.end_time.unwrap()));
    }

    #[test]
    fn qso_to_msgs_maps_date_time_on_and_off() {
        let m = metadata();
        let (logged, _adif) = qso_to_msgs(&m, 100, String::new());
        let OutMsg::QsoLogged {
            date_time_on,
            date_time_off,
            ..
        } = logged
        else {
            panic!("expected OutMsg::QsoLogged");
        };
        // start_time = 2020-10-30 12:34:40 UTC.
        assert_eq!(date_time_on, (2_459_153, 45_280_000));
        // end_time = 2020-10-30 12:34:56.789 UTC.
        assert_eq!(date_time_off, (2_459_153, 45_296_789));
    }

    #[test]
    fn qso_to_msgs_falls_back_to_start_time_when_end_time_is_none() {
        let mut m = metadata();
        m.end_time = None;
        let (logged, _adif) = qso_to_msgs(&m, 100, String::new());
        let OutMsg::QsoLogged {
            date_time_on,
            date_time_off,
            ..
        } = logged
        else {
            panic!("expected OutMsg::QsoLogged");
        };
        assert_eq!(date_time_off, date_time_on);
    }

    #[test]
    fn qso_to_msgs_maps_frequency_calls_grids_mode() {
        let m = metadata();
        let (logged, _adif) = qso_to_msgs(&m, 100, String::new());
        let OutMsg::QsoLogged {
            dx_call,
            dx_grid,
            tx_frequency,
            mode,
            operator_call,
            my_call,
            my_grid,
            ..
        } = logged
        else {
            panic!("expected OutMsg::QsoLogged");
        };
        assert_eq!(dx_call, "K1ABC");
        assert_eq!(dx_grid, "FN42");
        // brief: TxFrequency = `frequency as u64` (metadata.frequency is
        // already the actual RF freq — dial + audio offset — per the
        // qso.rs `set_dial_frequency_source` wiring, no further math here).
        assert_eq!(tx_frequency, 14_074_200);
        assert_eq!(mode, "FT8");
        assert_eq!(operator_call, "K5ARH");
        assert_eq!(my_call, "K5ARH");
        assert_eq!(my_grid, "EM12");
    }

    #[test]
    fn qso_to_msgs_maps_reports_and_tx_power() {
        let m = metadata();
        let (logged, _adif) = qso_to_msgs(&m, 100, String::new());
        let OutMsg::QsoLogged {
            report_sent,
            report_received,
            tx_power,
            ..
        } = logged
        else {
            panic!("expected OutMsg::QsoLogged");
        };
        assert_eq!(report_sent, "-10");
        assert_eq!(report_received, "-08");
        assert_eq!(tx_power, "100");
    }

    #[test]
    fn qso_to_msgs_maps_missing_reports_and_grids_to_empty_strings() {
        let mut m = metadata();
        m.reports = SignalReports {
            sent: None,
            received: None,
        };
        m.grids = GridSquares {
            ours: None,
            theirs: None,
        };
        m.their_callsign = None;
        let (logged, _adif) = qso_to_msgs(&m, 0, String::new());
        let OutMsg::QsoLogged {
            dx_call,
            dx_grid,
            my_grid,
            report_sent,
            report_received,
            tx_power,
            ..
        } = logged
        else {
            panic!("expected OutMsg::QsoLogged");
        };
        assert_eq!(dx_call, "");
        assert_eq!(dx_grid, "");
        assert_eq!(my_grid, "");
        assert_eq!(report_sent, "");
        assert_eq!(report_received, "");
        assert_eq!(tx_power, "0");
    }

    #[test]
    fn qso_to_msgs_builds_the_logged_adif_fragment_around_the_given_record() {
        let m = metadata();
        let record = "<call:5>K1ABC<band:3>20M<mode:3>FT8<EOR>\n".to_string();
        let (_logged, adif) = qso_to_msgs(&m, 100, record.clone());
        let OutMsg::LoggedAdif { adif } = adif else {
            panic!("expected OutMsg::LoggedAdif");
        };
        assert_eq!(
            adif,
            format!("<adif_ver:5>3.1.0\n<programid:8>pancetta\n<EOH>\n{record}")
        );
    }
}

#[cfg(test)]
mod reply_tests {
    use super::*;
    use pancetta_core::slot::SlotParity;

    /// A retained decode `(OutMsg::Decode, StoredKey)` ring entry, keyed by
    /// `(message, time_ms, delta_freq)` — the exact triple `reply_to_call`
    /// matches against. `slot_parity` is stored verbatim (as the decoder
    /// would hand it to `stored_key`, via `DecodedMessage::slot_parity`) —
    /// most tests here don't care about parity and pass `None`; the parity
    /// tests pass an explicit, deliberately-not-time-derived value to prove
    /// `reply_to_call` reads it back unchanged rather than recomputing it.
    fn stored(
        message: &str,
        time_ms: u32,
        delta_freq: u32,
        slot_parity: Option<SlotParity>,
    ) -> (OutMsg, StoredKey) {
        let out = OutMsg::Decode {
            new: true,
            time_ms,
            snr: 0,
            delta_time: 0.0,
            delta_freq,
            mode: "~".to_string(),
            message: message.to_string(),
            low_confidence: false,
            off_air: false,
        };
        let key = stored_key(&out, slot_parity).expect("Decode yields a StoredKey");
        (out, key)
    }

    /// An inbound `Reply(4)` echoing a decode's `(message, time_ms,
    /// delta_freq)` — the "double-click" GridTracker sends back.
    fn reply(message: &str, time_ms: u32, delta_freq: u32) -> InMsg {
        InMsg::Reply {
            time_ms,
            snr: 0,
            delta_time: 0.0,
            delta_freq,
            mode: "~".to_string(),
            message: message.to_string(),
            low_confidence: false,
            modifiers: 0,
        }
    }

    #[test]
    fn reply_matches_only_retained_decodes_and_extracts_cq_caller() {
        let mut ring = VecDeque::new();
        ring.push_back(stored("CQ W1AW FN31", 45_296_000, 1302, None));
        ring.push_back(stored("K1ABC W9XYZ -07", 45_296_000, 800, None));
        // Exact echo of a retained CQ → intent on W1AW, is_cq.
        let r = reply("CQ W1AW FN31", 45_296_000, 1302);
        let intent = reply_to_call(&r, &ring).unwrap();
        assert_eq!((intent.callsign.as_str(), intent.is_cq), ("W1AW", true));
        // Non-CQ decode matches but is flagged !is_cq (never arms TX).
        let r = reply("K1ABC W9XYZ -07", 45_296_000, 800);
        assert!(!reply_to_call(&r, &ring).unwrap().is_cq);
        // Unknown decode → None (silently dropped per protocol notes §5).
        assert!(reply_to_call(&reply("CQ NOBODY AA00", 1, 1), &ring).is_none());
        // CQ with directional prefix still extracts the caller.
        ring.push_back(stored("CQ DX ZL1XYZ RF80", 45_297_000, 400, None));
        let r = reply("CQ DX ZL1XYZ RF80", 45_297_000, 400);
        assert_eq!(reply_to_call(&r, &ring).unwrap().callsign, "ZL1XYZ");
    }

    #[test]
    fn a_reply_that_differs_in_any_key_field_does_not_match() {
        let mut ring = VecDeque::new();
        ring.push_back(stored("CQ W1AW FN31", 45_296_000, 1302, None));
        // Same message + delta_freq, different time.
        assert!(reply_to_call(&reply("CQ W1AW FN31", 45_296_001, 1302), &ring).is_none());
        // Same message + time, different delta_freq.
        assert!(reply_to_call(&reply("CQ W1AW FN31", 45_296_000, 1303), &ring).is_none());
        // Same time + delta_freq, different message text.
        assert!(reply_to_call(&reply("CQ W1AW EM10", 45_296_000, 1302), &ring).is_none());
    }

    #[test]
    fn frequency_hz_is_the_audio_offset_clamped_to_the_ft8_passband() {
        let mut ring = VecDeque::new();
        // In-band offset passes through unchanged.
        ring.push_back(stored("CQ W1AW FN31", 10, 1302, None));
        assert_eq!(
            reply_to_call(&reply("CQ W1AW FN31", 10, 1302), &ring)
                .unwrap()
                .frequency_hz,
            1302
        );
        // Below the passband floor → clamped up to 200.
        ring.push_back(stored("CQ K1ABC FN42", 20, 50, None));
        assert_eq!(
            reply_to_call(&reply("CQ K1ABC FN42", 20, 50), &ring)
                .unwrap()
                .frequency_hz,
            200
        );
        // Above the passband ceiling → clamped down to 3000 (not 2500 — see
        // AUDIO_PASSBAND_MAX_HZ's doc comment: 2500 was narrower than the
        // real FT8 passband and silently truncated genuine high-frequency
        // decodes).
        ring.push_back(stored("CQ N0AX EN10", 30, 9000, None));
        assert_eq!(
            reply_to_call(&reply("CQ N0AX EN10", 30, 9000), &ring)
                .unwrap()
                .frequency_hz,
            3000
        );
    }

    #[test]
    fn dx_parity_is_the_stored_parity_carried_through_unchanged_not_rederived() {
        // 45_296_000 ms = 45296 s; 45296 / 15 = 3019 (an ODD slot index), so a
        // re-derivation from time_ms via SlotParity::of would yield Odd. Store
        // Even instead — deliberately the OPPOSITE of what re-derivation would
        // produce — and assert reply_to_call still returns Even: proof it
        // reads the authoritative stored value, not a recomputation.
        let mut ring = VecDeque::new();
        ring.push_back(stored(
            "CQ W1AW FN31",
            45_296_000,
            1302,
            Some(SlotParity::Even),
        ));
        assert_eq!(
            reply_to_call(&reply("CQ W1AW FN31", 45_296_000, 1302), &ring)
                .unwrap()
                .dx_parity,
            Some(SlotParity::Even)
        );
        // 30_000 ms = 30 s; 30 / 15 = 2 (an EVEN slot index) — store Odd,
        // again the opposite of what re-derivation would give.
        ring.push_back(stored("CQ K1ABC FN42", 30_000, 600, Some(SlotParity::Odd)));
        assert_eq!(
            reply_to_call(&reply("CQ K1ABC FN42", 30_000, 600), &ring)
                .unwrap()
                .dx_parity,
            Some(SlotParity::Odd)
        );
        // No stored parity (decoder hadn't set slot_parity) ⇒ None passed
        // through, never defaulted or re-derived.
        ring.push_back(stored("CQ N0AX EN10", 40_000, 700, None));
        assert_eq!(
            reply_to_call(&reply("CQ N0AX EN10", 40_000, 700), &ring)
                .unwrap()
                .dx_parity,
            None
        );
    }

    #[test]
    fn qrz_is_treated_as_cq_and_extracts_the_caller() {
        let mut ring = VecDeque::new();
        ring.push_back(stored("QRZ W1AW FN31", 45_296_000, 1302, None));
        let intent = reply_to_call(&reply("QRZ W1AW FN31", 45_296_000, 1302), &ring).unwrap();
        assert_eq!((intent.callsign.as_str(), intent.is_cq), ("W1AW", true));
        // QRZ with a directional prefix still extracts the caller.
        ring.push_back(stored("QRZ DX ZL1XYZ RF80", 45_297_000, 400, None));
        let intent = reply_to_call(&reply("QRZ DX ZL1XYZ RF80", 45_297_000, 400), &ring).unwrap();
        assert_eq!((intent.callsign.as_str(), intent.is_cq), ("ZL1XYZ", true));
    }

    #[test]
    fn non_reply_inmsg_yields_no_intent() {
        let ring = VecDeque::new();
        assert!(reply_to_call(&InMsg::Replay, &ring).is_none());
        assert!(reply_to_call(&InMsg::Close, &ring).is_none());
    }
}

#[cfg(test)]
mod replay_gate_tests {
    use super::*;
    use crate::coordinator::ApplicationCoordinator;
    use pancetta_config::Config;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;

    /// A coordinator with the companion protocol *enabled* and pointed at a
    /// caller-owned loopback port, optionally in `--replay` mode.
    async fn coordinator_targeting(port: u16, replay: Option<PathBuf>) -> ApplicationCoordinator {
        let mut config = Config::default();
        config.network.wsjtx_udp.enabled = true;
        config.network.wsjtx_udp.destination = format!("127.0.0.1:{port}");
        ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            replay,
            None, // no test-tx
            1500.0,
            Arc::new(AtomicBool::new(false)),
            Vec::new(),                                             // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
            true,                                                   // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    /// Waits for the startup Status datagram (protocol notes §5: the enabled
    /// path sends one synchronously before its loop). `Ok` ⇒ a datagram
    /// arrived, `Err` ⇒ nothing did within the window.
    async fn wait_for_datagram(listener: &tokio::net::UdpSocket) -> bool {
        let mut buf = [0u8; 2048];
        tokio::time::timeout(Duration::from_millis(1500), listener.recv_from(&mut buf))
            .await
            .is_ok()
    }

    /// Control: proves the assertion below can actually fail — with the same
    /// config and no `--replay`, the startup Status datagram does arrive.
    #[tokio::test]
    async fn enabled_component_emits_its_startup_status_when_not_replaying() {
        let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut coordinator = coordinator_targeting(port, None).await;
        coordinator.start_wsjtx_udp_component().await.unwrap();
        assert!(
            wait_for_datagram(&listener).await,
            "a live run with wsjtx_udp enabled must emit its startup Status"
        );
    }

    /// `--replay` takes the drain-only path: no socket is bound, so nothing
    /// on the LAN (GridTracker, JTAlert, ...) is ever told that replayed
    /// historical traffic is a live reception.
    #[tokio::test]
    async fn replay_emits_no_datagram_even_with_the_component_enabled() {
        let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut coordinator =
            coordinator_targeting(port, Some(PathBuf::from("/nonexistent/replay/dir"))).await;
        coordinator.start_wsjtx_udp_component().await.unwrap();
        assert!(
            !wait_for_datagram(&listener).await,
            "--replay must not broadcast replayed decodes to companion apps"
        );
    }

    #[tokio::test]
    async fn pan298_logged_adif_follows_attribution_setting() {
        for enabled in [false, true] {
            let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let mut config = Config::default();
            config.network.wsjtx_udp.enabled = true;
            config.network.wsjtx_udp.destination = listener.local_addr().unwrap().to_string();
            config.logging.attribution_comment = enabled;
            let mut c = wsjtx_coordinator(config).await;
            let (tx, rx) = tokio::sync::broadcast::channel(4);
            c.wsjtx_qso_events_rx = Some(rx);
            c.start_wsjtx_udp_component().await.unwrap();
            let metadata = super::qso_logged_tests::metadata();
            tx.send(pancetta_qso::QsoEvent::QsoCompleted {
                qso_id: metadata.qso_id,
                metadata,
                state_history: vec![],
                messages: vec![],
            })
            .unwrap();
            let text = tokio::time::timeout(Duration::from_secs(3), async {
                let mut buf = [0; 8192];
                loop {
                    let (n, _) = listener.recv_from(&mut buf).await.unwrap();
                    let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                    if text.contains("<programid:8>pancetta") {
                        break text;
                    }
                }
            })
            .await
            .unwrap();
            assert_eq!(text.contains("Using cqdx.io & Pancetta"), enabled);
            c.shutdown_signal
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    // --- PAN-103: gate 2 (`allow_tx_initiation`) must follow the channel's
    // LIVE consent bit (the one a saved config edit flips), not the `cfg`
    // snapshot the task captured at startup. --------------------------------

    /// A coordinator with caller-owned `[network.wsjtx_udp]` settings. The
    /// agent audit log is pointed at a temp file because flipping consent
    /// through `handle_config_reload` appends `LocalConsentChanged` audit
    /// events.
    pub(super) async fn wsjtx_coordinator(mut config: Config) -> ApplicationCoordinator {
        config.network.station_agent.audit_log_path = Some(
            std::env::temp_dir()
                .join(format!(
                    "pancetta-pan103-wsjtx-{}-{}.log",
                    std::process::id(),
                    uuid::Uuid::new_v4()
                ))
                .to_string_lossy()
                .into_owned(),
        );
        ApplicationCoordinator::new(
            config,
            None,
            true, // no_audio
            true, // headless
            None, // no WAV
            None, // no replay
            None, // no test-tx
            1500.0,
            Arc::new(AtomicBool::new(false)),
            Vec::new(), // no config warnings
            std::env::temp_dir().join("pancetta-test-config.toml"),
            true, // test-only: assume TOML
            None, // PAN-270: no session-home override
        )
        .await
        .expect("coordinator creation should succeed")
    }

    /// A retained CQ decode fixture: stored under the wire triple
    /// (message "CQ W1AW FN31", time 45_296_000 ms, delta_freq 1302).
    fn cq_decode_fixture() -> pancetta_ft8::DecodedMessage {
        let mut d =
            pancetta_ft8::DecodedMessage::new(Ft8Message::default(), -5.0, 1.0, 1302.0, 0.2);
        d.text = "CQ W1AW FN31".to_string();
        // 2026-07-15 12:34:56 UTC → ((12*3600 + 34*60 + 56) * 1000) ms.
        d.timestamp = UtcTimestamp::from_ymd_hms(2026, 7, 15, 12, 34, 56)
            .unwrap()
            .into();
        d
    }

    /// Encode an inbound `Reply(4)` datagram the way a companion app would.
    /// `MAGIC`/`TYPE_REPLY` are private to `codec`, so their wire values are
    /// spelled out here (codec.rs's golden tests pin them).
    fn reply_datagram(id: &str, message: &str, time_ms: u32, delta_freq: u32) -> Vec<u8> {
        let mut w = codec::Writer::new();
        w.u32(0xadbc_cbda); // MAGIC
        w.u32(2); // schema
        w.u32(4); // TYPE_REPLY
        w.utf8(id);
        w.qtime_ms(time_ms);
        w.i32(-5);
        w.f64(0.2);
        w.u32(delta_freq);
        w.utf8("~");
        w.utf8(message);
        w.bool(false);
        w.u8(0); // Modifiers — GridTracker always sends 0
        w.into_vec()
    }

    /// Wait for the next datagram on the companion socket; returns its
    /// source address (the component's ephemeral socket).
    async fn recv_source(listener: &tokio::net::UdpSocket) -> Option<std::net::SocketAddr> {
        let mut buf = [0u8; 2048];
        match tokio::time::timeout(Duration::from_millis(1500), listener.recv_from(&mut buf)).await
        {
            Ok(Ok((_, from))) => Some(from),
            _ => None,
        }
    }

    /// Collect every message currently pending on a bus channel.
    fn drain(rx: &crossbeam_channel::Receiver<ComponentMessage>) -> Vec<ComponentMessage> {
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            out.push(msg);
        }
        out
    }

    /// Drive one Reply through the RUNNING component: seed the retention
    /// ring via the decoder's bus tap (the same `MessageType::DecodedMessage`
    /// fan-in `ft8.rs` produces), wait for the forwarded Decode datagram
    /// (proof the ring was drained and populated), then echo the decode back
    /// as a `Reply(4)` datagram from the companion socket (unicast source
    /// host == destination host, so gate 3 passes).
    async fn send_reply(
        coordinator: &ApplicationCoordinator,
        listener: &tokio::net::UdpSocket,
        component: std::net::SocketAddr,
    ) {
        let decode = ComponentMessage::new(
            ComponentId::Ft8Decoder,
            ComponentId::WsjtxUdp,
            MessageType::DecodedMessage(cq_decode_fixture()),
            Instant::now(),
        );
        coordinator
            .message_bus
            .send_message(decode)
            .await
            .expect("decode fan-in delivery");
        recv_source(listener)
            .await
            .expect("decode forwarded to the companion socket");
        let datagram = reply_datagram("WSJT-X - pancetta", "CQ W1AW FN31", 45_296_000, 1302);
        listener.send_to(&datagram, component).await.unwrap();
    }

    /// Wait for a `StartQso` caused by an accepted Reply; returns
    /// (callsign, remote_origin).
    async fn wait_for_start_qso(
        rx: &crossbeam_channel::Receiver<ComponentMessage>,
    ) -> Option<(String, bool)> {
        let deadline = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < deadline {
            for msg in drain(rx) {
                if let MessageType::QsoMessage(QsoMessage::StartQso {
                    callsign,
                    remote_origin,
                    ..
                }) = msg.message_type
                {
                    return Some((callsign, remote_origin));
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        None
    }

    /// Wait for a `remote.wsjtx` diagnostic whose text contains `needle`.
    async fn wait_for_wsjtx_diagnostic(
        rx: &crossbeam_channel::Receiver<ComponentMessage>,
        needle: &str,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_millis(2500);
        while Instant::now() < deadline {
            for msg in drain(rx) {
                if let MessageType::DiagnosticEvent { target, text, .. } = msg.message_type {
                    if target == "remote.wsjtx" && text.contains(needle) {
                        return true;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        false
    }

    /// Saving `allow_tx_initiation = false` must stop a RUNNING component
    /// from creating remote QSOs on an inbound Reply — gate 2 reads the
    /// channel's live consent bit (the one the config-reload path flips and
    /// audits), not the `cfg` snapshot captured at startup. Re-saving `true`
    /// restores initiation without a restart.
    #[tokio::test]
    async fn saved_consent_off_stops_reply_qso_initiation_live_and_on_restores_it() {
        let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut config = Config::default();
        config.network.wsjtx_udp.enabled = true;
        config.network.wsjtx_udp.allow_tx_initiation = true;
        config.network.wsjtx_udp.accept_udp_requests = true;
        config.network.wsjtx_udp.destination = format!("127.0.0.1:{port}");
        let mut coordinator = wsjtx_coordinator(config).await;
        let qso_rx = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Qso)
            .await
            .unwrap()
            .1;
        let tui_rx = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Tui)
            .await
            .unwrap()
            .1;
        coordinator.start_wsjtx_udp_component().await.unwrap();
        let component = recv_source(&listener).await.expect("startup Status");

        // Baseline: consent on → the Reply initiates a remote QSO.
        send_reply(&coordinator, &listener, component).await;
        let (callsign, remote_origin) = wait_for_start_qso(&qso_rx)
            .await
            .expect("consent on: Reply initiates a remote QSO");
        assert_eq!((callsign.as_str(), remote_origin), ("W1AW", true));

        // Save `allow_tx_initiation = false` (the PAN-103 live-apply path).
        let mut off = coordinator.config.read().await.clone();
        off.network.wsjtx_udp.allow_tx_initiation = false;
        coordinator
            .handle_config_reload(Ok((off, Vec::new())))
            .await;
        assert!(
            !coordinator
                .remote_tx_arm
                .lock()
                .unwrap()
                .channel_consent(pancetta_agent::arm::ConsentChannel::WsjtxUdp),
            "the live consent bit flipped"
        );

        // The same Reply must now be refused at gate 2: no remote QSO
        // object created (the downstream arm gate must not be the only
        // effect of the save).
        send_reply(&coordinator, &listener, component).await;
        assert!(
            wait_for_wsjtx_diagnostic(&tui_rx, "refused: allow_tx_initiation=false").await,
            "gate 2 must refuse with the live consent bit off"
        );
        assert!(
            drain(&qso_rx).iter().all(|m| !matches!(
                m.message_type,
                MessageType::QsoMessage(QsoMessage::StartQso { .. })
            )),
            "no StartQso may be created while consent is off"
        );

        // Re-saving `true` restores initiation live — no restart.
        let mut on = coordinator.config.read().await.clone();
        on.network.wsjtx_udp.allow_tx_initiation = true;
        coordinator.handle_config_reload(Ok((on, Vec::new()))).await;
        send_reply(&coordinator, &listener, component).await;
        assert!(
            wait_for_start_qso(&qso_rx).await.is_some(),
            "re-enabling consent must re-allow Reply initiation without a restart"
        );
    }

    /// Grant direction, same channel: the component started with consent
    /// OFF; a saved `allow_tx_initiation = true` must re-allow Reply
    /// initiation live (the startup snapshot said `false`).
    #[tokio::test]
    async fn saved_consent_on_re_allows_reply_initiation_without_restart() {
        let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut config = Config::default();
        config.network.wsjtx_udp.enabled = true;
        config.network.wsjtx_udp.allow_tx_initiation = false;
        config.network.wsjtx_udp.accept_udp_requests = true;
        config.network.wsjtx_udp.destination = format!("127.0.0.1:{port}");
        let mut coordinator = wsjtx_coordinator(config).await;
        let qso_rx = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Qso)
            .await
            .unwrap()
            .1;
        let tui_rx = coordinator
            .message_bus
            .get_or_create_channel(ComponentId::Tui)
            .await
            .unwrap()
            .1;
        coordinator.start_wsjtx_udp_component().await.unwrap();
        let component = recv_source(&listener).await.expect("startup Status");

        // Baseline: consent off at startup → refused, nothing initiated.
        send_reply(&coordinator, &listener, component).await;
        assert!(
            wait_for_wsjtx_diagnostic(&tui_rx, "refused: allow_tx_initiation=false").await,
            "consent off at startup: gate 2 refuses"
        );

        // Save `allow_tx_initiation = true` → the same Reply initiates live.
        let mut on = coordinator.config.read().await.clone();
        on.network.wsjtx_udp.allow_tx_initiation = true;
        coordinator.handle_config_reload(Ok((on, Vec::new()))).await;
        send_reply(&coordinator, &listener, component).await;
        let (callsign, remote_origin) = wait_for_start_qso(&qso_rx)
            .await
            .expect("consent re-enabled live: Reply initiates a remote QSO");
        assert_eq!((callsign.as_str(), remote_origin), ("W1AW", true));
    }
}

#[cfg(test)]
mod active_status_tests {
    use super::*;
    use pancetta_qso::{QsoId, QsoManager, QsoManagerConfig, QsoProgress, QsoState};
    use std::collections::HashMap;
    use std::sync::RwLock;

    pub(super) fn manager(mode: &str) -> QsoManager {
        QsoManager::new(QsoManagerConfig {
            our_callsign: "K5ARH".into(),
            our_grid: Some("EM12".into()),
            active_mode: mode.into(),
            ..Default::default()
        })
    }

    async fn contact(manager: &QsoManager, call: &str) -> (QsoId, QsoProgress) {
        let id = manager
            .respond_to_cq(call.into(), 1500.0, None)
            .await
            .unwrap();
        (id, manager.get_qso(id).await.unwrap())
    }

    pub(super) fn intent() -> super::super::LatestTxIntent {
        super::super::LatestTxIntent {
            message_text: "DL1ABC K5ARH R-10".into(),
            frequency_offset: 1500.0,
            tx_parity: None,
            origin: crate::message_bus::TxOrigin::Local,
            remote_client_key_id: None,
            attempt_id: None,
            request_queued: false,
        }
    }

    #[tokio::test]
    async fn active_qso_populates_status_fields() {
        let manager = manager("FT8");
        let mut q = contact(&manager, "DL1ABC").await;
        q.1.metadata.reports.sent = Some(-10);
        q.1.metadata.reports.received = Some(-17);
        q.1.metadata.partner_freq = Some(1302.0);
        q.1.metadata.grids.theirs = Some("JO62".into());
        let intents = RwLock::new(HashMap::from([(
            super::super::active_tx_qso_key(&q.0.to_string()),
            intent(),
        )]));
        super::super::settle_tx_intent(
            &intents,
            &super::super::active_tx_qso_key(&q.0.to_string()),
            &intent(),
            true,
        );
        let c = contact_status(Some(&q), &intents);
        assert_eq!(
            c,
            ContactStatus {
                dx_call: "DL1ABC".into(),
                report: "-10".into(),
                dx_grid: "JO62".into(),
                rx_df: 1302,
                tx_message: "DL1ABC K5ARH R-10".into(),
            }
        );
        let snapshot = StatusSnapshot {
            dial_frequency_hz: 14_074_000,
            mode: "FT8",
            tx_df_hz: 1500,
            tx_enabled: true,
            transmitting: false,
            decoding: false,
            contact: c,
        };
        let OutMsg::Status {
            dx_call,
            report,
            rx_df,
            tx_df,
            tx_message,
            tr_period,
            special_operation_mode,
            ..
        } = build_status(
            &snapshot,
            &StationIds {
                de_call: "K5ARH".into(),
                de_grid: "EM12".into(),
            },
        )
        else {
            panic!()
        };
        assert_eq!(
            (dx_call.as_str(), report.as_str(), tx_message.as_str()),
            ("DL1ABC", "-10", "DL1ABC K5ARH R-10")
        );
        assert_eq!(
            (rx_df, tx_df, tr_period, special_operation_mode),
            (1302, 1500, 15, 0)
        );
    }

    #[tokio::test]
    async fn status_selection_is_stable_across_input_order() {
        let manager = manager("FT8");
        let first = contact(&manager, "DL1ABC").await;
        let mut second = contact(&manager, "W1AW").await;
        second.1.metadata.start_time = first.1.metadata.start_time;
        let mut qsos = vec![first.clone(), second.clone()];
        let expected = first.0.to_string().min(second.0.to_string());
        assert_eq!(
            select_status_qso(&qsos, "FT8").unwrap().0.to_string(),
            expected
        );
        qsos.reverse();
        assert_eq!(
            select_status_qso(&qsos, "FT8").unwrap().0.to_string(),
            expected
        );
        qsos[0].1.metadata.start_time -= SignedDuration::from_secs(1);
        assert_eq!(select_status_qso(&qsos, "FT8").unwrap().0, qsos[0].0);
        qsos[0].1.metadata.their_callsign = None;
        assert_eq!(select_status_qso(&qsos, "FT8").unwrap().0, qsos[1].0);
        qsos[1].1.metadata.mode = "FT4".into();
        assert!(select_status_qso(&qsos, "FT8").is_none());
    }

    #[tokio::test]
    async fn terminal_qso_clears_or_reselects_status() {
        let manager = manager("FT8");
        let first = contact(&manager, "DL1ABC").await;
        let second = contact(&manager, "W1AW").await;
        let mut qsos = vec![first, second];
        qsos[0].1.state = QsoState::Completed {
            their_callsign: "DL1ABC".into(),
            frequency: 1500.0,
            completed_at: UtcTimestamp::now(),
            our_report: -10,
            their_report: -17,
            grid_square: None,
            duration_seconds: 60,
        };
        assert_eq!(select_status_qso(&qsos, "FT8").unwrap().0, qsos[1].0);
        manager.cancel_qso(qsos[1].0).await.unwrap();
        assert!(manager.get_qso(qsos[1].0).await.is_err());
        qsos[1].1.state = pancetta_qso::QsoState::Failed {
            reason: pancetta_qso::QsoFailureReason::UserCancelled,
            failed_at: UtcTimestamp::now(),
            last_state: Box::new(qsos[1].1.state.clone()),
        };
        assert!(select_status_qso(&qsos, "FT8").is_none());
        assert_eq!(
            contact_status(None, &RwLock::new(HashMap::new())),
            ContactStatus::default()
        );
    }

    #[tokio::test]
    async fn unqueued_intent_is_not_status_tx_message() {
        let manager = manager("FT8");
        let mut q = contact(&manager, "DL1ABC").await;
        let intents = RwLock::new(HashMap::from([(
            super::super::active_tx_qso_key(&q.0.to_string()),
            intent(),
        )]));
        assert_eq!(contact_status(Some(&q), &intents).tx_message, "");
        assert_eq!(contact_status(Some(&q), &intents).report, "");
        for bad in [f64::NAN, f64::INFINITY, -2.0, u32::MAX as f64 + 1.0] {
            q.1.metadata.partner_freq = Some(bad);
            assert_eq!(contact_status(Some(&q), &intents).rx_df, 0);
        }
        q.1.metadata.partner_freq = None;
        assert_eq!(contact_status(Some(&q), &intents).rx_df, 1500);
        let _ = std::panic::catch_unwind(|| {
            let _lock = intents.write().unwrap();
            panic!("poison test");
        });
        assert_eq!(contact_status(Some(&q), &intents).tx_message, "");
    }
}

#[cfg(test)]
mod ft4_component_tests {
    use super::active_status_tests::{intent, manager};
    use super::*;
    use crate::coordinator::ApplicationCoordinator;
    use pancetta_config::{Config, OperatingMode};

    pub(super) async fn setup() -> (
        ApplicationCoordinator,
        tokio::net::UdpSocket,
        tempfile::TempDir,
    ) {
        let scratch = tempfile::tempdir().unwrap();
        let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut config = Config::default();
        config.network.wsjtx_udp.enabled = true;
        config.network.wsjtx_udp.accept_udp_requests = true;
        config.network.wsjtx_udp.destination = listener.local_addr().unwrap().to_string();
        let coordinator = ApplicationCoordinator::new(
            config,
            None,
            true,
            true,
            None,
            None,
            None,
            1500.0,
            Arc::new(AtomicBool::new(false)),
            Vec::new(),
            scratch.path().join("config.toml"),
            true,
            Some(scratch.path().to_path_buf()),
        )
        .await
        .unwrap();
        (coordinator, listener, scratch)
    }

    pub(super) async fn receive(listener: &tokio::net::UdpSocket) -> (Vec<u8>, SocketAddr) {
        let mut bytes = [0u8; 4096];
        let (n, source) =
            tokio::time::timeout(Duration::from_secs(4), listener.recv_from(&mut bytes))
                .await
                .unwrap()
                .unwrap();
        (bytes[..n].to_vec(), source)
    }

    fn packet_type(bytes: &[u8]) -> u32 {
        u32::from_be_bytes(bytes[8..12].try_into().unwrap())
    }

    pub(super) async fn packet(listener: &tokio::net::UdpSocket, kind: u32) -> Vec<u8> {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let (bytes, _) = receive(listener).await;
                if packet_type(&bytes) == kind {
                    return bytes;
                }
            }
        })
        .await
        .unwrap()
    }

    pub(super) fn payload(bytes: &[u8]) -> codec::Reader<'_> {
        let mut r = codec::Reader::new(bytes);
        assert_eq!(r.read_u32(), Some(0xadbc_cbda));
        assert_eq!(r.read_u32(), Some(2));
        r.read_u32().unwrap();
        r.read_utf8().unwrap();
        r
    }

    pub(super) async fn send_decode(c: &ApplicationCoordinator, text: &str, dial: u64) -> OutMsg {
        let mut decoded =
            pancetta_ft8::DecodedMessage::new(Ft8Message::default(), -10.0, 1.0, 1302.0, 0.2);
        decoded.text = text.into();
        decoded.captured_dial_hz = Some(dial);
        let expected = decode_to_msg(&decoded, OperatingMode::Ft4).unwrap();
        c.message_bus
            .send_message(ComponentMessage::new(
                ComponentId::Ft8Decoder,
                ComponentId::WsjtxUdp,
                MessageType::DecodedMessage(decoded),
                Instant::now(),
            ))
            .await
            .unwrap();
        expected
    }

    pub(super) async fn stop(mut c: ApplicationCoordinator) {
        c.shutdown_signal.store(true, Ordering::Release);
        for (_, task) in c.named_task_handles.drain(..) {
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn ft4_live_decode_and_replay_reach_udp_listener() {
        let (mut c, listener, _scratch) = setup().await;
        c.active_protocol_mode
            .store(OperatingMode::Ft4.as_u8(), Ordering::Relaxed);
        c.start_wsjtx_udp_component().await.unwrap();
        let (first, source) = receive(&listener).await;
        assert_eq!(packet_type(&first), 1, "startup Status precedes any Decode");
        assert_eq!(status_contact(&first), ContactStatus::default());
        let id = c.config.read().await.network.wsjtx_udp.instance_id.clone();
        let one = send_decode(&c, "CQ DL1ABC JO62", 0).await;
        let two = send_decode(&c, "CQ W1AW FN31", 0).await;
        assert_eq!(packet(&listener, 2).await, one.encode(&id));
        assert_eq!(packet(&listener, 2).await, two.encode(&id));
        let mut replay = codec::Writer::new();
        replay.u32(0xadbc_cbda);
        replay.u32(2);
        replay.u32(7);
        replay.utf8(&id);
        listener.send_to(&replay.into_vec(), source).await.unwrap();
        for mut expected in [one, two] {
            if let OutMsg::Decode { new, .. } = &mut expected {
                *new = false;
            }
            assert_eq!(packet(&listener, 2).await, expected.encode(&id));
        }
        stop(c).await;
    }

    #[tokio::test]
    async fn ft4_startup_status_precedes_decode() {
        // Queue before the first receive to exercise startup ordering.
        let (mut c, listener, _scratch) = setup().await;
        c.active_protocol_mode
            .store(OperatingMode::Ft4.as_u8(), Ordering::Relaxed);
        c.start_wsjtx_udp_component().await.unwrap();
        let expected = send_decode(&c, "CQ DL1ABC JO62", 0).await;
        let first = receive(&listener).await.0;
        assert_eq!(packet_type(&first), 1);
        status_contact(&first);
        let id = c.config.read().await.network.wsjtx_udp.instance_id.clone();
        assert_eq!(packet(&listener, 2).await, expected.encode(&id));
        c.active_protocol_mode
            .store(OperatingMode::Ft8.as_u8(), Ordering::Relaxed);
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let bytes = packet(&listener, 1).await;
                status_contact(&bytes);
                let mut r = payload(&bytes);
                r.read_u64().unwrap();
                if r.read_utf8().as_deref() == Some("FT8") {
                    break;
                }
            }
        })
        .await
        .unwrap();
        stop(c).await;
    }

    #[tokio::test]
    async fn ft4_stale_band_decode_is_not_broadcast() {
        let (mut c, listener, _scratch) = setup().await;
        c.active_protocol_mode
            .store(OperatingMode::Ft4.as_u8(), Ordering::Relaxed);
        c.operating_frequency_hz
            .store(14_080_000, Ordering::Relaxed);
        c.start_wsjtx_udp_component().await.unwrap();
        send_decode(&c, "CQ STALE JO62", 7_047_500).await;
        let valid = send_decode(&c, "CQ DL1ABC JO62", 14_080_000).await;
        let unknown = send_decode(&c, "CQ W1AW FN31", 0).await;
        let id = c.config.read().await.network.wsjtx_udp.instance_id.clone();
        assert_eq!(packet(&listener, 2).await, valid.encode(&id));
        assert_eq!(packet(&listener, 2).await, unknown.encode(&id));
        // No third Decode may be hiding behind Status or heartbeat traffic.
        assert!(tokio::time::timeout(Duration::from_millis(500), async {
            loop {
                if packet_type(&receive(&listener).await.0) == 2 {
                    break;
                }
            }
        })
        .await
        .is_err());
        stop(c).await;
    }

    // Read all Status fields, retaining the contact fields this suite changes.
    fn status_contact(bytes: &[u8]) -> ContactStatus {
        let mut r = payload(bytes);
        r.read_u64().unwrap();
        let mode = r.read_utf8().unwrap();
        let dx_call = r.read_utf8().unwrap();
        let report = r.read_utf8().unwrap();
        r.read_utf8().unwrap();
        for _ in 0..3 {
            r.read_bool().unwrap();
        }
        let rx_df = r.read_u32().unwrap();
        r.read_u32().unwrap();
        r.read_utf8().unwrap();
        r.read_utf8().unwrap();
        let dx_grid = r.read_utf8().unwrap();
        r.read_bool().unwrap();
        r.read_utf8().unwrap();
        r.read_bool().unwrap();
        assert_eq!(r.read_u8(), Some(0));
        r.read_u32().unwrap();
        assert_eq!(r.read_u32(), Some(if mode == "FT4" { 7 } else { 15 }));
        r.read_utf8().unwrap();
        let tx_message = r.read_utf8().unwrap();
        assert_eq!(r.remaining(), 0);
        ContactStatus {
            dx_call,
            report,
            dx_grid,
            rx_df,
            tx_message,
        }
    }

    async fn until_contact(
        listener: &tokio::net::UdpSocket,
        expected: impl Fn(&ContactStatus) -> bool,
    ) -> ContactStatus {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                let c = status_contact(&packet(listener, 1).await);
                if expected(&c) {
                    return c;
                }
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn qso_only_changes_emit_status_before_heartbeat() {
        let (mut c, listener, _scratch) = setup().await;
        let manager = manager("FT8");
        let id = manager
            .respond_to_cq_with(
                "DL1ABC".into(),
                1500.0,
                None,
                pancetta_qso::CallInitiation::Manual,
                Some(1302.0),
                false,
                None,
            )
            .await
            .unwrap();
        c.qso_manager_watch.send_replace(Some(manager.clone()));
        c.start_wsjtx_udp_component().await.unwrap();
        until_contact(&listener, |s| s.dx_call == "DL1ABC" && s.rx_df == 1302).await;
        // Drain immediate timer ticks, so the change has to reach a later sample.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut buf = [0; 4096];
        while listener.try_recv_from(&mut buf).is_ok() {}
        let start = Instant::now();
        let published = intent();
        c.latest_tx_intent.write().unwrap().insert(
            super::super::active_tx_qso_key(&id.to_string()),
            published.clone(),
        );
        super::super::settle_tx_intent(
            &c.latest_tx_intent,
            &super::super::active_tx_qso_key(&id.to_string()),
            &published,
            true,
        );
        until_contact(&listener, |s| s.tx_message == "DL1ABC K5ARH R-10").await;
        let report = pancetta_qso::MessageType::SignalReport {
            to_station: "K5ARH".into(),
            from_station: "DL1ABC".into(),
            report: -17,
        };
        manager
            .process_message(
                report.clone(),
                "K5ARH DL1ABC -17".into(),
                1302.0,
                Some(-10.0),
            )
            .await
            .unwrap();
        until_contact(&listener, |s| s.report == "-10" && s.rx_df == 1302).await;
        // Two separate sightings confirm an RX-only partner drift, with held
        // station TX offset, dial and PTT unchanged.
        manager
            .process_message(
                report.clone(),
                "K5ARH DL1ABC -17".into(),
                1600.0,
                Some(-10.0),
            )
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(5100)).await;
        manager
            .process_message(report, "K5ARH DL1ABC -17".into(), 1600.0, Some(-10.0))
            .await
            .unwrap();
        until_contact(&listener, |s| s.rx_df == 1600 && s.report == "-10").await;
        manager.cancel_qso(id).await.unwrap();
        until_contact(&listener, |s| *s == ContactStatus::default()).await;
        assert!(start.elapsed() < HEARTBEAT_INTERVAL);
        stop(c).await;
    }

    #[tokio::test]
    async fn unqueued_intent_is_not_status_tx_message() {
        let (mut c, listener, _scratch) = setup().await;
        let manager = manager("FT8");
        let id = manager
            .respond_to_cq("DL1ABC".into(), 1302.0, None)
            .await
            .unwrap();
        c.qso_manager_watch.send_replace(Some(manager));
        let published = intent();
        c.latest_tx_intent.write().unwrap().insert(
            super::super::active_tx_qso_key(&id.to_string()),
            published.clone(),
        );
        c.start_wsjtx_udp_component().await.unwrap();
        until_contact(&listener, |s| {
            s.dx_call == "DL1ABC" && s.tx_message.is_empty()
        })
        .await;
        super::super::settle_tx_intent(
            &c.latest_tx_intent,
            &super::super::active_tx_qso_key(&id.to_string()),
            &published,
            true,
        );
        until_contact(&listener, |s| s.tx_message == published.message_text).await;
        stop(c).await;
    }

    #[tokio::test]
    async fn disabled_component_emits_no_datagrams() {
        let (mut c, listener, _scratch) = setup().await;
        c.config.write().await.network.wsjtx_udp.enabled = false;
        c.start_wsjtx_udp_component().await.unwrap();
        send_decode(&c, "CQ DL1ABC JO62", 0).await;
        let mut bytes = [0; 4096];
        assert!(
            tokio::time::timeout(Duration::from_millis(500), listener.recv_from(&mut bytes))
                .await
                .is_err()
        );
        stop(c).await;
    }

    #[tokio::test]
    async fn status_uses_replacement_qso_manager() {
        let (mut c, listener, _scratch) = setup().await;
        let old = manager("FT8");
        let first = old
            .respond_to_cq("DL1ABC".into(), 1302.0, None)
            .await
            .unwrap();
        old.respond_to_cq("W1AW".into(), 1800.0, None)
            .await
            .unwrap();
        c.qso_manager_watch.send_replace(Some(old.clone()));
        c.start_wsjtx_udp_component().await.unwrap();
        until_contact(&listener, |s| s.dx_call == "DL1ABC").await;
        old.cancel_qso(first).await.unwrap();
        until_contact(&listener, |s| s.dx_call == "W1AW" && s.rx_df == 1800).await;
        let new = manager("FT8");
        new.respond_to_cq("N4BP".into(), 1900.0, None)
            .await
            .unwrap();
        c.qso_manager_watch.send_replace(Some(new.clone()));
        until_contact(&listener, |s| {
            s.dx_call == "N4BP" && s.rx_df == 1900 && s.tx_message.is_empty()
        })
        .await;
        c.qso_manager_watch.send_replace(Some(manager("FT8")));
        until_contact(&listener, |s| *s == ContactStatus::default()).await;
        c.qso_manager_watch.send_replace(None);
        stop(c).await;
    }
}

#[cfg(test)]
mod replay_limit_tests {
    use super::*;

    #[test]
    fn replay_interval_boundaries() {
        let mut state = RequestState::default();
        let now = Instant::now();
        assert!(state.replay_allowed(now));
        assert!(!state.replay_allowed(now));
        assert!(!state.replay_allowed(now + Duration::from_millis(999)));
        assert!(state.replay_allowed(now + Duration::from_millis(1000)));
    }

    #[test]
    fn rejected_replays_do_not_extend_interval() {
        let mut state = RequestState::default();
        let now = Instant::now();
        assert!(state.replay_allowed(now));
        for ms in 1..1000 {
            assert!(!state.replay_allowed(now + Duration::from_millis(ms)));
        }
        assert_eq!(state.last_replay, Some(now));
        assert!(state.replay_allowed(now + REPLAY_MIN_INTERVAL));
    }

    #[test]
    fn budget_is_global_and_charged_before_sends() {
        let cfg = WsjtxUdpConfig {
            accept_udp_requests: true,
            allowed_request_hosts: vec!["192.0.2.1".into(), "192.0.2.2".into()],
            ..Default::default()
        };
        let dest = "224.0.0.73:2237".parse().unwrap();
        let mut state = RequestState::default();
        let now = Instant::now();
        assert!(state.admit(
            &cfg,
            "192.0.2.1:2000".parse().unwrap(),
            &dest,
            &InMsg::Replay
        ));
        assert!(state.replay_allowed(now)); // no send occurs, just like an empty or failed burst
        assert!(state.admit(
            &cfg,
            "192.0.2.2:2000".parse().unwrap(),
            &dest,
            &InMsg::Replay
        ));
        assert!(!state.replay_allowed(now));
        let hb = InMsg::Heartbeat {
            max_schema: 3,
            version: String::new(),
            revision: String::new(),
        };
        assert!(state.admit(&cfg, "192.0.2.1:3000".parse().unwrap(), &dest, &hb));
        assert!(!state.replay_allowed(now + Duration::from_millis(999)));
        assert!(state.replay_allowed(now + REPLAY_MIN_INTERVAL));
    }
}

#[cfg(test)]
mod pan312_component_tests {
    use super::ft4_component_tests::{packet, payload, receive, send_decode, setup, stop};
    use super::*;

    fn request(kind: u32, id: &str, auto: bool) -> Vec<u8> {
        let mut w = codec::Writer::new();
        w.u32(0xadbc_cbda);
        w.u32(2);
        w.u32(kind);
        w.utf8(id);
        if kind == 0 {
            w.u32(3);
            w.utf8("2.6.1");
            w.utf8("");
        }
        if kind == 8 {
            w.bool(auto);
        }
        w.into_vec()
    }

    async fn send(socket: &tokio::net::UdpSocket, dest: SocketAddr, kind: u32, auto: bool) {
        socket
            .send_to(&request(kind, "WSJT-X - pancetta", auto), dest)
            .await
            .unwrap();
    }

    async fn diagnostic(
        rx: &crossbeam_channel::Receiver<ComponentMessage>,
        needle: &str,
    ) -> (DiagnosticLevel, String) {
        tokio::time::timeout(Duration::from_secs(4), async {
            loop {
                while let Ok(msg) = rx.try_recv() {
                    if let MessageType::DiagnosticEvent {
                        target: "remote.wsjtx",
                        level,
                        text,
                        ..
                    } = msg.message_type
                    {
                        if text.contains(needle) {
                            return (level, text);
                        }
                    }
                }
                sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn halt_case(auto: bool) {
        let (mut c, peer, _scratch) = setup().await;
        let (_, qso) = c
            .message_bus
            .create_channel(ComponentId::Qso)
            .await
            .unwrap();
        let (_, tui) = c
            .message_bus
            .create_channel(ComponentId::Tui)
            .await
            .unwrap();
        c.start_wsjtx_udp_component().await.unwrap();
        let (_, dest) = receive(&peer).await;
        send(&peer, dest, 0, false).await;
        send(&peer, dest, 7, false).await;
        diagnostic(&tui, "Replay from").await; // Heartbeat processed before crossing sockets
        let forged = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        send(&forged, dest, 8, auto).await;
        let (level, text) = diagnostic(&tui, "refused request").await;
        assert_eq!(level, DiagnosticLevel::Warn);
        assert_eq!(
            text,
            format!(
                "refused request from {}: HaltTx",
                forged.local_addr().unwrap()
            )
        );
        assert!(!c.abort_current_tx.load(Ordering::Acquire));
        assert!(qso.try_recv().is_err());
        send(&peer, dest, 8, auto).await;
        diagnostic(&tui, "honored").await;
        assert!(c.abort_current_tx.load(Ordering::Acquire));
        let effects: Vec<_> = qso.try_iter().map(|m| m.message_type).collect();
        if auto {
            assert!(effects.is_empty());
        } else {
            assert_eq!(effects.len(), 2);
            assert!(matches!(
                effects[0],
                MessageType::QsoMessage(QsoMessage::CancelAllQsos)
            ));
            assert!(matches!(
                effects[1],
                MessageType::QsoMessage(QsoMessage::StopCq)
            ));
        }
        stop(c).await;
    }

    #[tokio::test]
    async fn wrong_port_halt_is_ignored_and_logged() {
        halt_case(false).await;
        halt_case(true).await;
    }

    #[tokio::test]
    async fn pinned_halt_does_not_require_initiation_consent() {
        halt_case(false).await;
    }

    #[tokio::test]
    async fn heartbeat_rebinds_peer_but_wrong_id_does_not() {
        let (mut c, peer, _scratch) = setup().await;
        let (_, tui) = c
            .message_bus
            .create_channel(ComponentId::Tui)
            .await
            .unwrap();
        c.start_wsjtx_udp_component().await.unwrap();
        let (_, dest) = receive(&peer).await;
        send(&peer, dest, 0, false).await;
        send(&peer, dest, 7, false).await;
        diagnostic(&tui, "Replay from").await;
        let next = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        next.send_to(&request(0, "wrong instance", false), dest)
            .await
            .unwrap();
        send(&next, dest, 8, true).await;
        diagnostic(&tui, "refused request").await;
        assert!(!c.abort_current_tx.load(Ordering::Acquire));
        send(&next, dest, 0, false).await;
        send(&next, dest, 8, true).await;
        diagnostic(&tui, "honored").await;
        assert!(c.abort_current_tx.load(Ordering::Acquire));
        c.abort_current_tx.store(false, Ordering::Release);
        send(&peer, dest, 8, true).await;
        diagnostic(&tui, "refused request").await;
        assert!(!c.abort_current_tx.load(Ordering::Acquire));
        stop(c).await;
    }

    async fn replays(empty: bool, refused_first: bool) {
        let (mut c, peer, _scratch) = setup().await;
        let (_, tui) = c
            .message_bus
            .create_channel(ComponentId::Tui)
            .await
            .unwrap();
        c.start_wsjtx_udp_component().await.unwrap();
        let (_, dest) = receive(&peer).await;
        // Consume the immediate Heartbeat and its Status before measuring Replay
        // Status output. The periodic unchanged Status sampler emits nothing.
        packet(&peer, 0).await;
        packet(&peer, 1).await;
        let mut expected = Vec::new();
        if !empty {
            for text in ["CQ W1AW FN31", "CQ K1ABC FN42", "CQ N0CALL EM00"] {
                send_decode(&c, text, 0).await;
                let live = packet(&peer, 2).await;
                let mut r = payload(&live);
                assert_eq!(r.read_bool(), Some(true));
                expected.push(live);
            }
        }
        send(&peer, dest, 0, false).await;
        send(&peer, dest, 8, true).await;
        diagnostic(&tui, "HaltTx from").await;
        c.abort_current_tx.store(false, Ordering::Release);
        if refused_first {
            let wrong = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
            send(&wrong, dest, 7, false).await;
            diagnostic(&tui, "refused request").await;
            peer.send_to(&request(7, "wrong instance", false), dest)
                .await
                .unwrap();
        }
        let start = Instant::now();
        for _ in 0..10 {
            send(&peer, dest, 7, false).await;
        }
        // Sequential diagnostics form a processing barrier for all ten requests.
        let mut honored = 0;
        let mut limited = 0;
        for _ in 0..10 {
            let (level, text) = diagnostic(&tui, "Replay from").await;
            assert_eq!(level, DiagnosticLevel::Info);
            if text.ends_with("honored") {
                honored += 1;
            } else {
                assert!(text.ends_with("ignored (rate-limited; minimum interval 1s)"));
                limited += 1;
            }
        }
        assert!(start.elapsed() < REPLAY_MIN_INTERVAL);
        assert_eq!((honored, limited), (1, 9));
        let mut replay_count = 0;
        let mut statuses = 0;
        while let Ok(Ok((n, _))) = {
            let mut buf = [0u8; 4096];
            let result =
                tokio::time::timeout(Duration::from_millis(30), peer.recv_from(&mut buf)).await;
            if let Ok(Ok((n, _))) = &result {
                let bytes = &buf[..*n];
                let kind = u32::from_be_bytes(bytes[8..12].try_into().unwrap());
                if kind == 2 {
                    let mut r = payload(bytes);
                    assert_eq!(r.read_bool(), Some(false));
                    let mut expected_bytes = expected[replay_count].clone();
                    // New is the first payload byte after the instance Id.
                    let index = 16 + "WSJT-X - pancetta".len();
                    expected_bytes[index] = 0;
                    assert_eq!(bytes, expected_bytes);
                    replay_count += 1;
                }
                if kind == 1 {
                    statuses += 1;
                }
            }
            result
        } {
            let _ = n;
        }
        assert_eq!(replay_count, expected.len());
        if empty {
            assert_eq!(statuses, 1, "only the accepted Replay emits Status");
        } else {
            // A changed Decoding flag may also produce a timer Status.
            assert!(
                (1..=2).contains(&statuses),
                "unexpected Status count: {statuses}"
            );
        }
        stop(c).await;
    }

    #[tokio::test]
    async fn ten_replays_produce_one_burst() {
        replays(false, false).await;
    }
    #[tokio::test]
    async fn empty_ring_replay_is_limited() {
        replays(true, false).await;
    }
    #[tokio::test]
    async fn refused_replay_does_not_consume_budget() {
        replays(false, true).await;
    }
}

#[cfg(test)]
#[path = "tests/auto_contact_mark_tests.rs"]
mod auto_contact_mark_tests;
#[cfg(test)]
#[path = "tests/decode_dt_scale_tests.rs"]
mod decode_dt_scale_tests;
