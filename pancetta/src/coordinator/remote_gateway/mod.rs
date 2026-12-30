//! Token-gated read-only remote view for Panino. Default OFF; loopback unless
//! explicitly exposed. Browser Origins are checked before WebSocket upgrade.
//! Authenticated clients receive the v1 snapshot and live deltas over ws://.
//! Inbound commands remain ignored; TLS (wss) is deferred. Connections are
//! bounded (PAN-612): at most 16 at once, a 5 s deadline for a complete
//! request head, and a client whose socket has accepted no bytes for 30 s is
//! dropped when a write to it is due.
pub(crate) mod auth;
pub(crate) mod serve;
pub(crate) mod translate;

#[cfg(test)]
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::ws::{close_code, CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use tokio::sync::{broadcast, RwLock};
use tokio::time::sleep;
use tracing::{debug, error, info, warn};

use pancetta_config::ConfigSection as _;
use pancetta_core::TxPolicy;
use pancetta_protocol::{ServerEvent, ServerFrame, StateSnapshot, Welcome, PROTOCOL_VERSION};

use crate::message_bus::{ComponentId, ComponentMessage, MessageBus, MessageType};

/// Maximum number of recent decodes to keep in the snapshot.
const RECENT_DECODES_CAP: usize = 100;

/// Additively relay a display event to the shared display feed, **only** when
/// someone needs it (the localhost gateway is enabled OR the station-agent
/// read stream is active). Centralizes the gate so each emit site (decode
/// fan-out, QSO snapshot, frequency, s-meter, TX status, split) is a single
/// additive call placed *after* the existing `→Tui`/`→Qso` send — those sends
/// are never modified, preserving the TUI's behavior exactly (additive-only
/// invariant).
///
/// Best-effort and fire-and-forget: a send error (no reader yet, channel
/// full) is logged at debug and never affects the caller's pipeline. When
/// nobody needs the feed this is a single relaxed atomic load and immediate
/// return — no clone, no send.
pub(crate) async fn relay_to_gateway(
    bus: &MessageBus,
    display_feed_enabled: &AtomicBool,
    source: ComponentId,
    msg: MessageType,
) {
    if !display_feed_enabled.load(Ordering::Relaxed) {
        return;
    }
    let m = ComponentMessage::new(source, ComponentId::RemoteGateway, msg, Instant::now());
    if let Err(e) = bus.send_message(m).await {
        debug!(target: "gateway", "relay to gateway failed: {e}");
    }
}

/// Shared bus→`ServerEvent` pump, started when EITHER the localhost gateway OR
/// the station agent read stream needs it. Owns the translation + rolling
/// snapshot so neither consumer duplicates `handle_bus_msg`.
pub(crate) struct DisplayFeed {
    /// Broadcast channel — the pump writes events here; each consumer
    /// (localhost websocket clients, the relay-connected station agent) holds
    /// its own `broadcast::Receiver<ServerEvent>` subscription.
    pub evt_tx: broadcast::Sender<ServerEvent>,
    /// Latest full station state, kept up to date by the bus pump. Sent as
    /// the `Welcome` snapshot to each new localhost client.
    pub snapshot: Arc<RwLock<StateSnapshot>>,
}

/// Shared state threaded through each axum handler.
#[derive(Clone)]
pub(crate) struct GatewayState {
    /// Broadcast channel — the pump writes events here; each connected client
    /// has its own `broadcast::Receiver<ServerEvent>` subscription.
    pub evt_tx: broadcast::Sender<ServerEvent>,
    /// Latest full station state. Sent as the `Welcome` snapshot to each new
    /// client and kept up-to-date by the bus pump.
    pub snapshot: Arc<RwLock<StateSnapshot>>,
    /// Server version string embedded in the `Welcome` frame.
    pub server_version: String,
    /// Admission policy applied to every connection: the browser-Origin
    /// allow-list (before upgrade) and the `hello` gateway token (before
    /// any station data is sent).
    pub auth: auth::GatewayAuth,
    /// Connection-level limits (PAN-612): the cap and header deadline the
    /// accept loop enforces, and the send deadline [`handle_socket`] applies.
    pub limits: auth::GatewayLimits,
}

/// Build the axum `Router` for the gateway (routes: `GET /ws`).
pub(crate) fn build_router(state: GatewayState) -> Router {
    Router::new()
        .route("/ws", get(ws_handler))
        .with_state(state)
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    headers: HeaderMap,
    State(state): State<GatewayState>,
    progress: Option<Extension<serve::WriteProgress>>,
) -> Response {
    if !state.auth.origin_allowed(headers.get(header::ORIGIN)) {
        let origin = headers
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("<non-ascii>");
        warn!("remote_gateway refused a browser connection from origin {origin:?} (not in allowed_origins)");
        return (StatusCode::FORBIDDEN, "origin not allowed").into_response();
    }
    ws.max_message_size(auth::MAX_INBOUND_BYTES)
        .max_frame_size(auth::MAX_INBOUND_BYTES)
        .on_upgrade(move |socket| handle_socket(socket, state, progress.map(|p| p.0)))
}

async fn await_authenticated_hello(
    socket: &mut WebSocket,
    auth: &auth::GatewayAuth,
    deadline: tokio::time::Instant,
) -> Result<(), auth::AuthFailure> {
    loop {
        match tokio::time::timeout_at(deadline, socket.recv()).await {
            Err(_) => return Err(auth::AuthFailure::NoHelloInTime),
            Ok(Some(Ok(Message::Text(text)))) => return auth.check_hello(&text),
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            Ok(Some(Ok(Message::Binary(_)))) => return Err(auth::AuthFailure::NotHello),
            Ok(Some(Ok(Message::Close(_))) | None) => {
                return Err(auth::AuthFailure::ClosedBeforeHello)
            }
            Ok(Some(Err(_))) => return Err(auth::AuthFailure::ConnectionErrorBeforeHello),
        }
    }
}

/// One send to an authenticated client, bounded by `send_timeout` (PAN-612).
/// Returns `false` when the caller must drop the client: the send failed, or
/// the socket has accepted no bytes for `send_timeout` because the client
/// stopped reading. The deadline runs from the last time the socket accepted
/// bytes (`progress`), not from the start of this send, so a client that was
/// already stalled when this write came due is dropped at once, while a send
/// the socket keeps accepting bytes for is never cut off. Without `progress`
/// (a router served outside [`serve::serve_gateway`]) it runs from the start
/// of the send. No Close frame follows a deadline: it would block on the
/// same stalled socket. Dropping the socket frees its broadcast subscription
/// and its connection slot.
async fn send_bounded(
    socket: &mut WebSocket,
    text: String,
    send_timeout: Duration,
    progress: Option<&serve::WriteProgress>,
) -> bool {
    let started = tokio::time::Instant::now();
    let last_progress = || progress.map_or(started, serve::WriteProgress::last);
    let send = socket.send(Message::Text(text.into()));
    tokio::pin!(send);
    loop {
        let deadline = last_progress() + send_timeout;
        tokio::select! {
            // The send goes first, so a socket with room takes the write even
            // when the last progress is older than the deadline.
            biased;
            result = &mut send => return result.is_ok(),
            () = tokio::time::sleep_until(deadline) => {
                if last_progress() + send_timeout > tokio::time::Instant::now() {
                    continue;
                }
                warn!("remote_gateway dropped a client that stopped reading (send deadline elapsed)");
                return false;
            }
        }
    }
}

async fn handle_socket(
    mut socket: WebSocket,
    state: GatewayState,
    progress: Option<serve::WriteProgress>,
) {
    // The admission deadline: the hello must arrive by it, and a refusal's
    // Close write gets only what is left of it (PAN-612).
    let admission_deadline = tokio::time::Instant::now() + state.auth.hello_timeout;
    if let Err(why) = await_authenticated_hello(&mut socket, &state.auth, admission_deadline).await
    {
        warn!(
            "remote_gateway closed a connection that did not authenticate ({})",
            why.as_str()
        );
        // No Close frame for a peer that is already gone or whose socket has
        // errored (e.g. an oversized first frame) — the write would be
        // pointless or fail, and 1008 "authentication required" would
        // mislabel a size/protocol failure.
        // The Close write gets only what is left of the admission deadline
        // (PAN-612), so an unauthenticated socket stays within the header
        // plus hello window: past the deadline (no hello in time) it is
        // attempted once and skipped if the socket cannot take it at once.
        if !matches!(
            why,
            auth::AuthFailure::ClosedBeforeHello | auth::AuthFailure::ConnectionErrorBeforeHello
        ) {
            let _ = tokio::time::timeout_at(
                admission_deadline,
                socket.send(Message::Close(Some(CloseFrame {
                    code: close_code::POLICY,
                    reason: "authentication required".into(),
                }))),
            )
            .await;
        }
        return;
    }
    // Subscribe BEFORE reading the snapshot so no event is missed between the
    // snapshot read and the start of the forward loop.
    let mut rx = state.evt_tx.subscribe();

    let welcome = {
        let snap = state.snapshot.read().await.clone();
        ServerFrame::welcome(Welcome {
            protocol_version: PROTOCOL_VERSION,
            server_version: state.server_version.clone(),
            snapshot: snap,
        })
    };

    match serde_json::to_string(&welcome) {
        Ok(txt) => {
            // axum 0.8: Message::Text wraps axum::extract::ws::Utf8Bytes;
            // String implements Into<Utf8Bytes>.
            if !send_bounded(
                &mut socket,
                txt,
                state.limits.send_timeout,
                progress.as_ref(),
            )
            .await
            {
                return;
            }
        }
        Err(e) => {
            warn!(target: "gateway", "failed to serialize Welcome: {e}");
            return;
        }
    }

    loop {
        tokio::select! {
            ev = rx.recv() => match ev {
                Ok(event) => {
                    if let Ok(txt) = serde_json::to_string(&ServerFrame::event(event)) {
                        if !send_bounded(
                            &mut socket,
                            txt,
                            state.limits.send_timeout,
                            progress.as_ref(),
                        )
                        .await
                        {
                            break;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    debug!(target: "gateway", "client lagged, dropped {n} events");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            inbound = socket.recv() => match inbound {
                Some(Ok(Message::Text(t))) => {
                    // v1 is read-only: ignore commands; control is a later sub-plan.
                    debug!(
                        target: "gateway",
                        "ignoring inbound client frame ({} bytes, read-only v1)",
                        t.len()
                    );
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {} // ping / pong / binary — ignored
                Some(Err(_)) => break,
            }
        }
    }
}

/// The dial frequency (Hz) to enrich a remote decode event with: the
/// frequency the decode's own audio window was captured on
/// (`DecodedMessage::captured_dial_hz`), falling back to `live_dial_hz` when
/// unstamped (`None`) or still at the "not yet established" sentinel
/// (`Some(0)` — see `dsp.rs`'s `last_known_dial_hz`/`cur_dial_hz`).
///
/// PAN-67 review round 4: reloading `op_freq` live here would reintroduce
/// the same race already fixed for the TUI and PSKReporter — decoding is
/// real CPU work, so a band switch mid-decode could label an old-band
/// reception under the operator's new band for remote-display clients too.
fn remote_decode_dial_hz(decoded: &pancetta_ft8::DecodedMessage, live_dial_hz: u64) -> u64 {
    match decoded.captured_dial_hz {
        Some(hz) if hz != 0 => hz,
        _ => live_dial_hz,
    }
}

/// Translate one bus message, broadcast the resulting `ServerEvent`, and fold
/// it into the rolling snapshot. Decoded frames are enriched with dial
/// frequency, station-lookup flags, and our callsign here rather than in the
/// pure `translate` layer.
async fn handle_bus_msg(
    msg: &MessageType,
    op_freq: &AtomicU64,
    lookup: &crate::priority_evaluator::CachedStationLookup,
    our_callsign: &str,
    evt_tx: &broadcast::Sender<ServerEvent>,
    snapshot: &RwLock<StateSnapshot>,
    spectrum_seq: &AtomicU64,
) {
    use pancetta_qso::priority::WorkedStationLookup as _;

    let event = match msg {
        MessageType::DecodedMessage(decoded) => {
            let dial_hz = remote_decode_dial_hz(decoded, op_freq.load(Ordering::Relaxed)) as f64;
            let call = decoded.message.from_callsign.as_deref();
            let (worked_before, needed, atno) = match call {
                Some(c) if !c.is_empty() => {
                    let freq = dial_hz + decoded.frequency_offset;
                    // PAN-93: `needed` only from a loaded cqdx list; never
                    // the scorer's guess while the list is unknown.
                    let (needed, atno) = lookup.display_needed_atno(c);
                    (lookup.is_duplicate(c, freq), needed, atno)
                }
                _ => (false, false, false),
            };
            let view = translate::decoded_to_view(
                decoded,
                dial_hz,
                our_callsign,
                worked_before,
                needed,
                atno,
            );
            {
                let mut s = snapshot.write().await;
                s.recent_decodes.push(view.clone());
                if s.recent_decodes.len() > RECENT_DECODES_CAP {
                    let excess = s.recent_decodes.len() - RECENT_DECODES_CAP;
                    s.recent_decodes.drain(0..excess);
                }
            }
            ServerEvent::decoded(view)
        }

        MessageType::SpectrumRow {
            audio_bin_start_hz,
            bin_width_hz,
            mags_db,
            timestamp,
        } => {
            let dial_hz = op_freq.load(Ordering::Relaxed) as f64;
            let seq = spectrum_seq.fetch_add(1, Ordering::Relaxed);
            translate::spectrum_row_to_event(
                *audio_bin_start_hz,
                *bin_width_hz,
                mags_db,
                *timestamp,
                dial_hz,
                seq,
            )
        }

        other => match translate::server_event_from_bus(other) {
            Some(ev) => {
                // Fold scalar / aggregate state into the snapshot so new
                // clients that connect later get the current picture.
                {
                    let mut s = snapshot.write().await;
                    match &ev {
                        ServerEvent::ActiveQsos { qsos, pending } => {
                            s.active_qsos = qsos.clone();
                            s.pending_calls = pending.clone();
                        }
                        ServerEvent::Frequency { frequency_hz, .. } => {
                            s.frequency_hz = *frequency_hz;
                        }
                        ServerEvent::Split { tx_hz } => {
                            s.split_tx_hz = *tx_hz;
                        }
                        ServerEvent::Mode { mode } => {
                            s.mode = mode.clone();
                        }
                        // PAN-341: fold the policy so a localhost client that
                        // connects AFTER the change still gets the current
                        // value in its Welcome snapshot — without this fold
                        // only the live event would reach already-connected
                        // clients.
                        ServerEvent::TxPolicy { policy } => {
                            s.tx_policy = *policy;
                        }
                        _ => {}
                    }
                }
                ev
            }
            None => return, // not a gateway-relevant message
        },
    };

    // `send` errors only when there are no active subscribers — that is fine.
    let _ = evt_tx.send(event);
}

/// PAN-341 test seam: run ONE already-delivered bus message through the
/// display-feed pump body ([`handle_bus_msg`]) so sibling test modules
/// (station agent, TUI relay) can prove producer → pump → peer delivery
/// through the real translation and snapshot fold without a live
/// coordinator. Production uses the spawned pump task, never this.
#[cfg(test)]
pub(crate) async fn pump_bus_message_for_tests(
    msg: &MessageType,
    evt_tx: &broadcast::Sender<ServerEvent>,
    snapshot: &RwLock<StateSnapshot>,
) {
    let op_freq = AtomicU64::new(14_074_000);
    let lookup = crate::priority_evaluator::CachedStationLookup::new();
    let spectrum_seq = AtomicU64::new(0);
    handle_bus_msg(
        msg,
        &op_freq,
        &lookup,
        "K5ARH",
        evt_tx,
        snapshot,
        &spectrum_seq,
    )
    .await;
}

impl super::ApplicationCoordinator {
    /// Start the shared bus→`ServerEvent` pump (translation + rolling
    /// snapshot) when EITHER the localhost `remote_gateway` is enabled OR the
    /// station agent's read stream will need it
    /// ([`super::station_agent::station_agent_active`] — kept as a single
    /// predicate so the two gates never drift apart: a mismatch would either
    /// start the feed nobody reads, or leave a consumer wanting a feed that
    /// was never started).
    ///
    /// When neither consumer needs the feed, a no-op drain task is spawned so
    /// additive dual-target bus sends (which include
    /// `ComponentId::RemoteGateway`) never fill the channel and spam "Channel
    /// full" warnings — this mirrors today's disabled-gateway behavior
    /// exactly. `display_feed_enabled` is set to match the computed gate
    /// either way, so `relay_to_gateway`'s emit sites reflect reality.
    ///
    /// `--replay` ([`super::ApplicationCoordinator::replay_mode`]): the gate is
    /// hoisted over the WHOLE disjunction — neither consumer may pull the pump
    /// up under replay. A replay run with `[network.remote_gateway].enabled =
    /// true` and/or an active (enabled + paired + allow-listed) station agent
    /// takes the drain path exactly like a fully disabled config — no pump,
    /// nothing for `start_remote_gateway_component` to serve and nothing for
    /// the station agent's read stream to relay off-box. Gating only the
    /// gateway half of the OR (the shape this had before) left the pump running
    /// for an active station agent, which then broadcast replayed decodes to
    /// every connected relay peer. Same class of gap as
    /// PSKReporter/cqdx.io/WSJT-X UDP.
    pub(crate) async fn start_display_feed(&mut self) -> Result<()> {
        let config = self.config.read().await;
        let replay_mode = self.replay_mode();
        let gateway_configured_enabled = config.network.remote_gateway.enabled;
        let station_agent_configured_active = super::station_agent::station_agent_active(
            &config.network.station_agent,
            &config.network.cqdx,
        );
        let our_callsign = config.station.callsign.clone();
        drop(config);

        // Replay gate ANDed over the whole disjunction, NOT over one operand:
        // a consumer that would otherwise want the feed must not be able to
        // start it under `--replay`.
        let wants_feed =
            (gateway_configured_enabled || station_agent_configured_active) && !replay_mode;
        self.display_feed_enabled
            .store(wants_feed, Ordering::Relaxed);

        let (_gw_tx, gw_rx) = self
            .message_bus
            .get_or_create_channel(ComponentId::RemoteGateway)
            .await?;

        if !wants_feed {
            if replay_mode && (gateway_configured_enabled || station_agent_configured_active) {
                info!(
                    gateway = gateway_configured_enabled,
                    station_agent = station_agent_configured_active,
                    "Replay mode: display feed suppressed -- replayed decodes are not live traffic"
                );
            } else {
                info!(
                    "display_feed: no consumer enabled (gateway off, station agent inert) — draining"
                );
            }
            let shutdown = self.shutdown_signal.clone();
            let drain_handle = tokio::spawn(async move {
                while !shutdown.load(Ordering::Acquire) {
                    loop {
                        match gw_rx.try_recv() {
                            Ok(_) => {}
                            Err(crossbeam_channel::TryRecvError::Empty) => break,
                            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                                return Ok::<(), anyhow::Error>(());
                            }
                        }
                    }
                    sleep(Duration::from_millis(100)).await;
                }
                Ok(())
            });
            self.named_task_handles
                .push((ComponentId::RemoteGateway, drain_handle));
            self.display_feed = None;
            return Ok(());
        }

        // Broadcast channel: pump → all consumers (localhost clients AND/OR
        // the station agent's established relay peers).
        let (evt_tx, _evt_rx0) = broadcast::channel::<ServerEvent>(1024);

        // Snapshot: seeded from current atomics; kept live by the pump.
        let snapshot = Arc::new(RwLock::new(StateSnapshot {
            frequency_hz: self.operating_frequency_hz.load(Ordering::Relaxed),
            split_tx_hz: self.split_tx_frequency_hz.load(Ordering::Relaxed),
            tx_policy: TxPolicy::from_u8(self.tx_policy.load(Ordering::Acquire)),
            mode: super::mode_str(pancetta_config::OperatingMode::from_u8(
                self.active_protocol_mode().load(Ordering::Relaxed),
            ))
            .to_string(),
            dx_hunter: Vec::new(),
            active_qsos: Vec::new(),
            pending_calls: Vec::new(),
            recent_decodes: Vec::new(),
        }));

        // ── Bus pump: translate bus messages → broadcast + snapshot ──────────
        // `spectrum_seq` is monotone for the lifetime of this pump (i.e. per
        // display-feed session) — dispensa Q-0024's `seq`, used by consumers
        // to detect dropped spectrum frames.
        let spectrum_seq = Arc::new(AtomicU64::new(0));
        let pump = {
            let shutdown = self.shutdown_signal.clone();
            let op_freq = self.operating_frequency_hz.clone();
            let lookup = self.cached_lookup.clone();
            let evt_tx_pump = evt_tx.clone();
            let snapshot_pump = snapshot.clone();
            let our_callsign_pump = our_callsign.clone();
            let spectrum_seq_pump = spectrum_seq.clone();

            tokio::spawn(async move {
                while !shutdown.load(Ordering::Acquire) {
                    loop {
                        match gw_rx.try_recv() {
                            Ok(m) => {
                                handle_bus_msg(
                                    &m.message_type,
                                    &op_freq,
                                    &lookup,
                                    &our_callsign_pump,
                                    &evt_tx_pump,
                                    &snapshot_pump,
                                    &spectrum_seq_pump,
                                )
                                .await;
                            }
                            Err(crossbeam_channel::TryRecvError::Empty) => break,
                            Err(crossbeam_channel::TryRecvError::Disconnected) => {
                                return Ok::<(), anyhow::Error>(());
                            }
                        }
                    }
                    sleep(Duration::from_millis(100)).await;
                }
                Ok(())
            })
        };

        self.named_task_handles
            .push((ComponentId::RemoteGateway, pump));
        self.display_feed = Some(DisplayFeed { evt_tx, snapshot });
        // Only reachable with `!replay_mode`, so the `configured` booleans are
        // exactly the per-consumer "wants the feed" values here.
        info!(
            gateway = gateway_configured_enabled,
            station_agent = station_agent_configured_active,
            "display_feed started"
        );
        Ok(())
    }

    /// Start the token-gated read-only gateway. Invalid configuration never binds.
    /// Default OFF, loopback unless explicitly exposed. Consumes the shared `DisplayFeed`
    /// started by [`Self::start_display_feed`] — this component itself only
    /// ever gates on its OWN `[network.remote_gateway].enabled` flag (and,
    /// same as every other outbound integration, on
    /// [`super::ApplicationCoordinator::replay_mode`]) exactly as before the
    /// pump was hoisted out: the localhost server never starts just because
    /// the station agent wants a feed.
    ///
    /// Under `--replay` this never binds the listener, regardless of config
    /// — `start_display_feed` already withholds the feed from this consumer
    /// in that case (`display_feed` is `None` unless the station agent
    /// independently wants it), but the socket bind is also refused here
    /// directly so a non-loopback `bind_addr` never has even a brief window
    /// where replayed decodes could reach a connected client.
    pub(crate) async fn start_remote_gateway_component(&mut self) -> Result<()> {
        let config = self.config.read().await;
        let gw_cfg = config.network.remote_gateway.clone();
        drop(config);

        if !gw_cfg.enabled {
            info!("remote_gateway disabled in configuration");
            return Ok(());
        }

        if self.replay_mode() {
            info!("Replay mode: remote_gateway localhost server not started -- replayed decodes are not live traffic");
            return Ok(());
        }

        let Some(feed) = self.display_feed.as_ref() else {
            // Defensive only: the `replay_mode()` early return above already
            // covers replay, and outside replay `start_display_feed`'s gate
            // ORs in this exact `enabled` flag, so this branch should be
            // unreachable in practice either way. Fail soft (no localhost
            // server) rather than panic.
            warn!("remote_gateway enabled but display_feed unavailable — localhost server not started");
            return Ok(());
        };

        if let Err(e) = gw_cfg.validate_section() {
            error!("remote_gateway not started: {e}");
            return Ok(());
        }
        let Ok(bind_addr) = gw_cfg.socket_addr() else {
            return Ok(());
        };
        // Re-check the exposure opt-in at the bind site itself (PAN-99, PAN-524).
        if let Err(e) = gw_cfg.check_bind_exposure(bind_addr) {
            error!("remote_gateway not started: {e}");
            return Ok(());
        }
        let exposed = !bind_addr.ip().is_loopback();
        let state = GatewayState {
            evt_tx: feed.evt_tx.clone(),
            snapshot: feed.snapshot.clone(),
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            auth: auth::GatewayAuth::new(
                gw_cfg.auth_token.as_deref().unwrap_or_default(),
                &gw_cfg.allowed_origins,
            ),
            limits: auth::GatewayLimits::production(),
        };

        // ── axum WebSocket server, bounded accept loop (PAN-612) ──────────────
        let server = {
            let shutdown = self.shutdown_signal.clone();

            tokio::spawn(async move {
                let listener = tokio::net::TcpListener::bind(bind_addr).await?;
                let local = listener.local_addr()?;
                let limits = state.limits;
                let max = limits.max_connections;
                if exposed {
                    warn!("remote_gateway listening on ws://{local}/ws (read-only, NETWORK-EXPOSED by allow_network_exposure, unencrypted, max {max} connections, clients must authenticate)");
                } else {
                    info!("remote_gateway listening on ws://{local}/ws (read-only, loopback only, max {max} connections, clients must authenticate)");
                }
                let router = build_router(state);
                serve::serve_gateway(listener, router, limits, shutdown).await?;
                Ok::<(), anyhow::Error>(())
            })
        };

        self.named_task_handles
            .push((ComponentId::RemoteGateway, server));
        info!("remote_gateway component started");
        Ok(())
    }
}

#[cfg(test)]
mod remote_decode_dial_hz_tests {
    use super::remote_decode_dial_hz;

    fn decoded_at(captured_dial_hz: Option<u64>) -> pancetta_ft8::DecodedMessage {
        let mut d = pancetta_ft8::DecodedMessage::new(
            pancetta_ft8::Ft8Message::default(),
            -10.0,
            0.5,
            1500.0,
            0.1,
        );
        d.captured_dial_hz = captured_dial_hz;
        d
    }

    /// PAN-67 review round 4: a remote-display client must see the band the
    /// decode's own audio was captured on, not whatever the rig has since
    /// moved to.
    #[test]
    fn uses_the_captured_dial_not_the_live_one() {
        let old_band_decode = decoded_at(Some(7_074_000));
        assert_eq!(
            remote_decode_dial_hz(&old_band_decode, 14_074_000),
            7_074_000
        );
    }

    #[test]
    fn falls_back_to_live_dial_when_uncaptured() {
        let unstamped_decode = decoded_at(None);
        assert_eq!(
            remote_decode_dial_hz(&unstamped_decode, 14_074_000),
            14_074_000
        );
    }

    #[test]
    fn falls_back_to_live_dial_when_captured_is_zero() {
        let zero_captured_decode = decoded_at(Some(0));
        assert_eq!(
            remote_decode_dial_hz(&zero_captured_decode, 14_074_000),
            14_074_000
        );
    }
}

// ── Integration test ─────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "tests/qso_logged_tests.rs"]
mod qso_logged_tests;

#[cfg(test)]
#[path = "tests/qso_ended_tests.rs"]
mod qso_ended_tests;

#[cfg(test)]
#[path = "tests/connection_limits_tests.rs"]
mod connection_limits_tests;

#[cfg(test)]
mod server_tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use pancetta_core::TxPolicy;
    use pancetta_protocol::{ClientFrame, Hello, PROTOCOL_VERSION};

    pub(super) fn empty_snapshot() -> StateSnapshot {
        StateSnapshot {
            frequency_hz: 14_074_000,
            split_tx_hz: 0,
            tx_policy: TxPolicy::Full,
            mode: "FT8".to_string(),
            dx_hunter: vec![],
            active_qsos: vec![],
            pending_calls: vec![],
            recent_decodes: vec![],
        }
    }

    use std::net::SocketAddr;
    use tokio_tungstenite::tungstenite::{
        self, client::IntoClientRequest, protocol::frame::coding::CloseCode,
        Message as ClientMessage,
    };
    pub(super) type WsStream = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;
    pub(super) const TEST_TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

    async fn spawn_gateway(
        snapshot: StateSnapshot,
        allowed_origins: &[&str],
        hello_timeout: Duration,
        limits: auth::GatewayLimits,
    ) -> (SocketAddr, broadcast::Sender<ServerEvent>) {
        spawn_gateway_shared(
            Arc::new(RwLock::new(snapshot)),
            allowed_origins,
            hello_timeout,
            limits,
        )
        .await
    }

    /// The [`GatewayState`] [`spawn_gateway_shared`] serves, with its event
    /// sender, for tests that drive [`serve::serve_gateway`] themselves.
    pub(super) fn test_state(
        snapshot: Arc<RwLock<StateSnapshot>>,
        allowed_origins: &[&str],
        hello_timeout: Duration,
        limits: auth::GatewayLimits,
    ) -> (GatewayState, broadcast::Sender<ServerEvent>) {
        let (evt_tx, _) = broadcast::channel(16);
        let mut auth = auth::GatewayAuth::new(
            TEST_TOKEN,
            &allowed_origins
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
        );
        auth.hello_timeout = hello_timeout;
        let state = GatewayState {
            evt_tx: evt_tx.clone(),
            snapshot,
            server_version: "v0.9.9-test".into(),
            auth,
            limits,
        };
        (state, evt_tx)
    }

    /// [`spawn_gateway`] over an already-shared snapshot, so a test can keep
    /// pumping bus messages into the same state a later Welcome reads. Serves
    /// through the production [`serve::serve_gateway`]; the shutdown flag is
    /// never set, so the server lives as long as the test runtime.
    pub(super) async fn spawn_gateway_shared(
        snapshot: Arc<RwLock<StateSnapshot>>,
        allowed_origins: &[&str],
        hello_timeout: Duration,
        limits: auth::GatewayLimits,
    ) -> (SocketAddr, broadcast::Sender<ServerEvent>) {
        let (state, evt_tx) = test_state(snapshot, allowed_origins, hello_timeout, limits);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(serve::serve_gateway(
            listener,
            build_router(state),
            limits,
            Arc::new(AtomicBool::new(false)),
        ));
        (addr, evt_tx)
    }

    pub(super) fn hello_text(token: Option<&str>) -> String {
        serde_json::to_string(&ClientFrame::hello(Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name: "test".into(),
            client_version: "0".into(),
            gateway_token: token.map(str::to_owned),
        }))
        .unwrap()
    }

    pub(super) async fn connect(
        addr: SocketAddr,
        origin: Option<&str>,
    ) -> Result<(WsStream, tungstenite::handshake::client::Response), tungstenite::Error> {
        let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
        if let Some(origin) = origin {
            request
                .headers_mut()
                .insert("origin", origin.parse().unwrap());
        }
        tokio::time::timeout(
            Duration::from_secs(5),
            tokio_tungstenite::connect_async(request),
        )
        .await
        .expect("connect deadline")
    }

    pub(super) async fn next_message(
        ws: &mut WsStream,
    ) -> Option<Result<ClientMessage, tungstenite::Error>> {
        tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("read deadline")
    }

    async fn assert_policy_close(ws: &mut WsStream) {
        match next_message(ws).await.unwrap().unwrap() {
            ClientMessage::Close(Some(frame)) => {
                assert_eq!(frame.code, CloseCode::Policy);
                assert_eq!(frame.reason, "authentication required");
            }
            other => panic!("expected policy close without station data, got {other:?}"),
        }
        // Drain the close handshake too: there must not be a later snapshot/event.
        while let Some(Ok(message)) = next_message(ws).await {
            assert!(!matches!(message, ClientMessage::Text(_)));
        }
    }

    #[tokio::test]
    async fn client_without_credential_gets_no_welcome() {
        let mut snapshot = empty_snapshot();
        snapshot.pending_calls.push(pancetta_protocol::PendingCall {
            callsign: "W1SECRET".into(),
            dx_parity: None,
            waited_secs: 3,
        });
        let (addr, evt_tx) = spawn_gateway(
            snapshot,
            &[],
            Duration::from_millis(200),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, None).await.unwrap();
        let _ = evt_tx.send(ServerEvent::TxStatus { active: true });
        assert_eq!(
            evt_tx.receiver_count(),
            0,
            "unauthenticated client subscribed"
        );
        assert_policy_close(&mut ws).await;
    }

    async fn assert_origin_refused(origin: &str) {
        let (addr, _) = spawn_gateway(
            empty_snapshot(),
            &[],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        match connect(addr, Some(origin)).await {
            Err(tungstenite::Error::Http(response)) => {
                assert_eq!(response.status(), 403);
                assert_eq!(
                    response.body().as_deref(),
                    Some(b"origin not allowed".as_slice())
                );
            }
            other => panic!("expected HTTP 403, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn untrusted_browser_origin_is_refused_before_upgrade() {
        assert_origin_refused("http://untrusted.example").await;
    }

    #[tokio::test]
    async fn null_origin_is_refused_before_upgrade() {
        assert_origin_refused("null").await;
    }

    async fn assert_first_text_refused(text: String) {
        let (addr, _) = spawn_gateway(
            empty_snapshot(),
            &[],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, None).await.unwrap();
        ws.send(ClientMessage::Text(text.into())).await.unwrap();
        assert_policy_close(&mut ws).await;
    }

    #[tokio::test]
    async fn hello_without_token_is_closed_without_welcome() {
        assert_first_text_refused(hello_text(None)).await;
    }

    #[tokio::test]
    async fn hello_with_wrong_token_is_closed_without_welcome() {
        assert_first_text_refused(hello_text(Some("wrong"))).await;
    }

    #[tokio::test]
    async fn non_hello_first_frame_is_closed_without_welcome() {
        let (addr, _) = spawn_gateway(
            empty_snapshot(),
            &[],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, None).await.unwrap();
        ws.send(ClientMessage::Text(
            r#"{"frame":"command","command":{"cmd":"stopCq"}}"#.into(),
        ))
        .await
        .unwrap();
        // A later valid hello cannot repair a rejected first frame.
        let _ = ws
            .send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
            .await;
        assert_policy_close(&mut ws).await;
    }

    #[tokio::test]
    async fn oversized_first_message_is_rejected_without_welcome() {
        let (addr, _) = spawn_gateway(
            empty_snapshot(),
            &[],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, None).await.unwrap();
        let _ = ws
            .send(ClientMessage::Text("x".repeat(128 * 1024).into()))
            .await;
        match next_message(&mut ws).await {
            None | Some(Err(_)) | Some(Ok(ClientMessage::Close(_))) => {}
            other => panic!("expected termination without station data, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn allowed_browser_origin_with_token_gets_welcome() {
        let (addr, _) = spawn_gateway(
            empty_snapshot(),
            &["http://localhost:8081"],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, Some("HTTP://LocalHost:8081")).await.unwrap();
        ws.send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
            .await
            .unwrap();
        let message = next_message(&mut ws).await.unwrap().unwrap();
        assert!(matches!(
            serde_json::from_str::<ServerFrame>(message.to_text().unwrap()).unwrap(),
            ServerFrame::Welcome { .. }
        ));
    }

    #[tokio::test]
    async fn authenticated_client_gets_welcome_then_events() {
        let (addr, evt_tx) = spawn_gateway(
            empty_snapshot(),
            &[],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, None).await.unwrap();
        ws.send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
            .await
            .unwrap();
        let message = next_message(&mut ws).await.unwrap().unwrap();
        assert!(matches!(
            serde_json::from_str::<ServerFrame>(message.to_text().unwrap()).unwrap(),
            ServerFrame::Welcome { .. }
        ));
        evt_tx.send(ServerEvent::TxStatus { active: true }).unwrap();
        let message = next_message(&mut ws).await.unwrap().unwrap();
        assert!(matches!(
            serde_json::from_str::<ServerFrame>(message.to_text().unwrap()).unwrap(),
            ServerFrame::Event {
                event: ServerEvent::TxStatus { active: true }
            }
        ));
    }

    #[tokio::test]
    async fn welcome_snapshot_reflects_initial_state() {
        let mut snap = empty_snapshot();
        snap.frequency_hz = 7_074_000;
        snap.split_tx_hz = 7_075_500;
        snap.tx_policy = TxPolicy::RespondOnly;
        let (addr, _) = spawn_gateway(
            snap,
            &[],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, None).await.unwrap();
        ws.send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
            .await
            .unwrap();
        let message = next_message(&mut ws).await.unwrap().unwrap();
        match serde_json::from_str::<ServerFrame>(message.to_text().unwrap()).unwrap() {
            ServerFrame::Welcome { welcome } => {
                assert_eq!(welcome.snapshot.frequency_hz, 7_074_000);
                assert_eq!(welcome.snapshot.split_tx_hz, 7_075_500);
                assert_eq!(welcome.snapshot.tx_policy, TxPolicy::RespondOnly);
                assert_eq!(welcome.server_version, "v0.9.9-test");
                assert_eq!(welcome.protocol_version, PROTOCOL_VERSION);
            }
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tx_policy_updates_event_and_welcome_snapshot() {
        // PAN-341: a policy transition processed by the pump must BOTH
        // broadcast the `txPolicy` event AND fold into the snapshot — here
        // with no subscriber connected at all — so the NEXT authenticated
        // localhost client's Welcome carries the updated value instead of
        // the value seeded at pump start.
        let (evt_tx, mut rx) = broadcast::channel::<ServerEvent>(16);
        let snapshot = Arc::new(RwLock::new(empty_snapshot()));
        assert_eq!(snapshot.read().await.tx_policy, TxPolicy::Full);

        // The pump's own test pattern: feed the bus message directly. No
        // consumer is subscribed (rx alone, kept for the event assertion).
        handle_bus_msg(
            &MessageType::TxPolicyStatus {
                policy: TxPolicy::RespondOnly,
            },
            &AtomicU64::new(14_074_000),
            &crate::priority_evaluator::CachedStationLookup::new(),
            "K5ARH",
            &evt_tx,
            &snapshot,
            &AtomicU64::new(0),
        )
        .await;

        match rx.recv().await.unwrap() {
            ServerEvent::TxPolicy { policy } => assert_eq!(policy, TxPolicy::RespondOnly),
            other => panic!("expected TxPolicy, got {other:?}"),
        }
        assert_eq!(
            snapshot.read().await.tx_policy,
            TxPolicy::RespondOnly,
            "the fold must update the snapshot even with no subscribers"
        );

        // A client that connects only now sees the folded value in Welcome.
        let snapshot_for_server = snapshot.clone();
        let (addr, _) = spawn_gateway_shared(
            snapshot_for_server,
            &[],
            Duration::from_secs(5),
            auth::GatewayLimits::production(),
        )
        .await;
        let (mut ws, _) = connect(addr, None).await.unwrap();
        ws.send(ClientMessage::Text(hello_text(Some(TEST_TOKEN)).into()))
            .await
            .unwrap();
        let message = next_message(&mut ws).await.unwrap().unwrap();
        match serde_json::from_str::<ServerFrame>(message.to_text().unwrap()).unwrap() {
            ServerFrame::Welcome { welcome } => {
                assert_eq!(welcome.snapshot.tx_policy, TxPolicy::RespondOnly);
            }
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn spectrum_row_bus_message_increments_seq_and_uses_dial_freq() {
        let (evt_tx, mut rx) = broadcast::channel::<ServerEvent>(16);
        let snapshot = RwLock::new(empty_snapshot());
        let op_freq = AtomicU64::new(14_074_000);
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        let spectrum_seq = AtomicU64::new(0);

        let msg = MessageType::SpectrumRow {
            audio_bin_start_hz: 0.0,
            bin_width_hz: 2.93,
            mags_db: vec![-100.0, -90.0],
            timestamp: UtcTimestamp::now(),
        };

        // Two bus messages through the same pump state should get distinct,
        // increasing seq values (dispensa Q-0024's drop-detection contract).
        handle_bus_msg(
            &msg,
            &op_freq,
            &lookup,
            "K5ARH",
            &evt_tx,
            &snapshot,
            &spectrum_seq,
        )
        .await;
        handle_bus_msg(
            &msg,
            &op_freq,
            &lookup,
            "K5ARH",
            &evt_tx,
            &snapshot,
            &spectrum_seq,
        )
        .await;

        let e1 = rx.recv().await.unwrap();
        let e2 = rx.recv().await.unwrap();
        match (e1, e2) {
            (ServerEvent::Spectrum { spectrum: s1 }, ServerEvent::Spectrum { spectrum: s2 }) => {
                assert_eq!(s1.bin_start_hz, 14_074_000.0, "RF-absolute from dial freq");
                assert_eq!(s1.seq, 0);
                assert_eq!(s2.seq, 1);
            }
            other => panic!("expected two Spectrum events, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn decoded_view_needed_is_false_while_cqdx_list_unknown() {
        // PAN-93: the remote `needed` bool is true only when cqdx's loaded
        // list names the entity, never the scorer's guess while unknown.
        let (evt_tx, mut rx) = broadcast::channel::<ServerEvent>(16);
        let snapshot = RwLock::new(empty_snapshot());
        let op_freq = AtomicU64::new(14_074_000);
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        let spectrum_seq = AtomicU64::new(0);
        let msg = MessageType::DecodedMessage(pancetta_ft8::DecodedMessage::new(
            pancetta_ft8::Ft8Message {
                from_callsign: Some("JA1ABC".into()),
                ..Default::default()
            },
            -10.0,
            1.0,
            1500.0,
            0.0,
        ));
        let mut needed_after = Vec::new();
        for loaded in [false, true] {
            if loaded {
                lookup.update_needed_dxcc(std::collections::HashSet::from(["JA".to_owned()]));
            }
            handle_bus_msg(
                &msg,
                &op_freq,
                &lookup,
                "K5ARH",
                &evt_tx,
                &snapshot,
                &spectrum_seq,
            )
            .await;
            match rx.recv().await.unwrap() {
                ServerEvent::Decoded { decoded } => needed_after.push(decoded.needed),
                other => panic!("expected Decoded, got {other:?}"),
            }
        }
        assert_eq!(needed_after, vec![false, true]);
    }

    #[tokio::test]
    async fn tx_placement_update_bus_message_becomes_placement_event() {
        use pancetta_qso::frequency::{FrequencyCandidate, PlacementSnapshot};

        let (evt_tx, mut rx) = broadcast::channel::<ServerEvent>(16);
        let snapshot_state = RwLock::new(empty_snapshot());
        let op_freq = AtomicU64::new(14_074_000);
        let lookup = crate::priority_evaluator::CachedStationLookup::new();
        let spectrum_seq = AtomicU64::new(0);

        let placement_snapshot = PlacementSnapshot {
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
        let msg = MessageType::TxPlacementUpdate {
            snapshot: placement_snapshot,
        };

        handle_bus_msg(
            &msg,
            &op_freq,
            &lookup,
            "K5ARH",
            &evt_tx,
            &snapshot_state,
            &spectrum_seq,
        )
        .await;

        let event = rx.recv().await.unwrap();
        match event {
            ServerEvent::Placement { placement } => {
                assert_eq!(placement.slices.len(), 1);
                assert_eq!(placement.slices[0].offset_hz, 1500.0);
                assert_eq!(placement.openness, vec![3, 2, 0]);
            }
            other => panic!("expected Placement, got {other:?}"),
        }
    }
}
