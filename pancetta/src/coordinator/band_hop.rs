//! PAN-385: config mapping for the autonomous band scheduler and the hop
//! executor that carries out an operator `ChangeBand`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pancetta_core::utc_window::UtcWindow;
use pancetta_core::Band;
use tracing::{info, warn};

use crate::message_bus::{
    ComponentId, ComponentMessage, MessageBus, MessageType, QsoMessage, RigControlMessage,
};

#[cfg(test)]
#[path = "band_hop/tests/config_tests.rs"]
mod config_tests;
#[cfg(test)]
#[path = "band_hop/tests/execute_tests.rs"]
mod execute_tests;

/// Distinct bands of `autonomous.band_plan` and `band_hopping.bands`
/// (classified by dial), in first-seen order: the opportunity poll's
/// candidate set.
pub(crate) fn opportunity_candidate_bands(
    config: &pancetta_config::autonomous::AutonomousConfig,
) -> Vec<Band> {
    let mut out: Vec<Band> = Vec::new();
    let plan_bands = config
        .band_plan
        .iter()
        .flat_map(|w| w.bands.iter())
        .filter_map(|name| name.parse::<Band>().ok());
    let list_bands = config
        .band_hopping
        .bands
        .iter()
        .filter_map(|b| Band::from_frequency(b.dial_frequency));
    for band in plan_bands.chain(list_bands) {
        if !out.contains(&band) {
            out.push(band);
        }
    }
    out
}

/// The operator's band-hopping config from `[autonomous.band_hopping]` and
/// `[[autonomous.band_plan]]`. A plan window whose `utc` or band names do not
/// parse is skipped with a warning (config validation rejects both, so this
/// only guards a config that bypassed validation).
pub(crate) fn qso_band_hopping_config(
    config: &pancetta_config::autonomous::AutonomousConfig,
) -> pancetta_qso::autonomous::BandHoppingConfig {
    let hopping = &config.band_hopping;
    let plan = config
        .band_plan
        .iter()
        .filter_map(|window| {
            let parsed = match window.utc.parse::<UtcWindow>() {
                Ok(parsed) => parsed,
                Err(e) => {
                    warn!(
                        "autonomous.band_plan: skipping window {:?}: {}",
                        window.utc, e
                    );
                    return None;
                }
            };
            let mut bands = Vec::with_capacity(window.bands.len());
            for name in &window.bands {
                match name.parse::<Band>() {
                    Ok(band) => bands.push(band),
                    Err(_) => {
                        warn!(
                            "autonomous.band_plan: skipping window {:?}: unknown band {:?}",
                            window.utc, name
                        );
                        return None;
                    }
                }
            }
            Some(pancetta_qso::BandPlanEntry {
                window: parsed,
                bands,
            })
        })
        .collect();
    pancetta_qso::autonomous::BandHoppingConfig {
        enabled: hopping.enabled,
        hop_threshold: hopping.hop_threshold,
        bands: hopping
            .bands
            .iter()
            .map(|b| pancetta_qso::autonomous::BandEntry {
                dial_frequency: b.dial_frequency,
                band_name: b.band_name.clone(),
                priority: b.priority,
            })
            .collect(),
        plan,
        needed_activity: hopping.needed_activity,
        needed_idle_secs: hopping.needed_idle_secs,
        grey_line: hopping.grey_line,
    }
}

/// Shared state the hop executor reads and writes. Built once by the
/// Autonomous task.
#[derive(Clone)]
pub(crate) struct BandHopCtx {
    pub bus: MessageBus,
    /// The shared dial atomic.
    pub operating_frequency_hz: Arc<AtomicU64>,
    /// C9 dedup anchor: pancetta commanded this dial.
    pub last_freq_command: Arc<std::sync::Mutex<Option<(u64, Instant)>>>,
    /// Split TX dial (0 = simplex); a band change clears it.
    pub split_tx_hz: Arc<AtomicU64>,
    /// Remote gateway display-feed gate for the split relay.
    pub display_feed_enabled: Arc<AtomicBool>,
    /// The TX worker's keyed flag.
    pub ptt_active: Arc<AtomicBool>,
    /// Every key-down passes this gate before its PTT-on enqueue.
    pub ptt_sync_gate: Arc<tokio::sync::Mutex<()>>,
    /// PAN-451: the QSO task holds this across each decode's stale-band
    /// check and transitions; the hop holds it from its exchange read to the
    /// end of its retune.
    pub qso_transition_gate: Arc<tokio::sync::Mutex<()>>,
    /// FT4 mode: hop to the band's FT4 dial instead of the configured FT8 one.
    pub active_is_ft4: bool,
    /// PAN-447: the coordinator's Fox mode flag. While it is set no hop is
    /// carried out: a Fox stays on its band and keeps calling.
    pub fox_mode: Arc<AtomicBool>,
}

/// PAN-451: how long a hop waits for `qso_transition_gate` before it reports
/// `QSO update in progress` and is retried next slot.
pub(crate) const QSO_TRANSITION_WAIT: Duration = Duration::from_secs(1);

/// The Diagnostics waiting line for a hop held back by partner-answered
/// `exchanges`, or `None` when there are none.
pub(crate) fn exchange_waiting_text(
    reason: &pancetta_qso::BandHopReason,
    exchanges: &[String],
) -> Option<String> {
    match exchanges {
        [] => None,
        [partner] => Some(reason.waiting_text(&format!("QSO with {partner} in progress"))),
        many => Some(reason.waiting_text(&format!("{} QSOs in progress", many.len()))),
    }
}

/// The Diagnostics waiting line for a hop held back by Fox mode (PAN-447)
/// or by partner-answered `exchanges`, or `None` when neither holds it.
/// Fox mode wins: it holds the hop however many exchanges are running.
pub(crate) fn hop_hold_text(
    reason: &pancetta_qso::BandHopReason,
    fox_mode_on: bool,
    exchanges: &[String],
) -> Option<String> {
    if fox_mode_on {
        return Some(reason.waiting_text("Fox mode is on"));
    }
    exchange_waiting_text(reason, exchanges)
}

/// What `execute_band_hop` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BandHopOutcome {
    /// The dial moved and `SetFrequency` was enqueued for Hamlib (or no
    /// Hamlib route exists, as in `--replay`).
    Moved { previous_hz: u64, dial_hz: u64 },
    /// Nothing was sent; the text says why (Diagnostics overlay line).
    Waiting(String),
}

/// Carry out an operator `ChangeBand` (PAN-385, PAN-287 style). Waits,
/// sending nothing, while Fox mode is on (PAN-447), while a partner has
/// answered or while the rig is keyed (rechecked under
/// `ptt_sync_gate`). The gate is only tried,
/// never awaited: a held gate means a key-down is under way, so the hop
/// waits for the next slot, which reads fresh exchanges, instead of
/// acting on this one after an unbounded wait. The exchange read and retune
/// run under `qso_transition_gate`, waited for at most `QSO_TRANSITION_WAIT`.
/// Otherwise, under the gate,
/// stores the dial, stamps the C9 anchor, tears down QSOs and clears split on
/// a band change, then sends `SetFrequency`, and reports why in one
/// Diagnostics line. A `SetFrequency` the registered Hamlib route refuses
/// (full or disconnected) restores the dial and C9 anchor and waits; the
/// teardown and split clear already sent are not undone (as in
/// `spot_call::qsy_send`). With no Hamlib route the hop counts as moved, as
/// before. Never locks the autonomous operator, so it is safe under
/// `ptt_sync_gate`.
pub(crate) async fn execute_band_hop(
    ctx: &BandHopCtx,
    dial_frequency: u64,
    reason: &pancetta_qso::BandHopReason,
    manager: Option<pancetta_qso::QsoManager>,
) -> BandHopOutcome {
    let Ok(_transition) =
        tokio::time::timeout(QSO_TRANSITION_WAIT, ctx.qso_transition_gate.lock()).await
    else {
        return BandHopOutcome::Waiting(reason.waiting_text("QSO update in progress"));
    };
    let exchanges = super::spot_call::exchange_in_progress(manager).await;
    if let Some(text) = hop_hold_text(reason, ctx.fox_mode.load(Ordering::Relaxed), &exchanges) {
        return BandHopOutcome::Waiting(text);
    }
    // FT4-mode dial override: the band-hop config carries FT8 dials. In FT4
    // mode, resolve the hopped band and substitute its FT4 sub-band
    // frequency. If the band has no FT4 frequency (e.g. 60m/160m) or can't
    // be resolved, keep the configured (FT8) dial and warn. FT8 mode never
    // enters this branch (byte-identical).
    let dial_frequency = if ctx.active_is_ft4 {
        match Band::from_frequency(dial_frequency).and_then(|b| b.ft4_frequency()) {
            Some(ft4) => ft4,
            None => {
                warn!(
                    target: "operator.override",
                    "FT4 mode: no FT4 dial for band-hop target {} Hz; using configured (FT8) dial",
                    dial_frequency
                );
                dial_frequency
            }
        }
    } else {
        dial_frequency
    };
    let bus = &ctx.bus;
    let old_freq_hz = {
        // PAN-287: every key-down passes `ptt_sync_gate` before its PTT-on
        // enqueue, so a keyed recheck and the retune under the gate cannot
        // interleave with a key-down. A held gate is a key-down under way.
        let Ok(_gate) = ctx.ptt_sync_gate.try_lock() else {
            return BandHopOutcome::Waiting(reason.waiting_text("rig is keyed"));
        };
        if super::spot_call::rig_is_keyed(&ctx.ptt_active, bus) {
            return BandHopOutcome::Waiting(reason.waiting_text("rig is keyed"));
        }
        // C9 — the autonomous operator is changing band. An active QSO can't
        // complete on the new band, so tear active QSOs down (same mechanism
        // as the TUI SetFrequency path) before/at the band switch. Capture
        // the *old* dial freq, update the shared atomic, and stamp the dedup
        // anchor so the hamlib poll loop doesn't double-fire when it reads
        // the new freq back off the rig.
<<<<<<< HEAD
        let Some((old_freq_hz, previous_anchor, stamp)) = bus.mode_dial.begin_qsy(
            &ctx.last_freq_command,
            &ctx.operating_frequency_hz,
            dial_frequency,
        ) else {
            return BandHopOutcome::Waiting(reason.waiting_text("rig command anchor unavailable"));
=======
        let (old_freq_hz, previous_anchor) = {
            // Confirming retunes check this stamp before publishing a dial.
            let anchor = ctx.last_freq_command.lock();
            let old_freq_hz = ctx.operating_frequency_hz.load(Ordering::Relaxed);
            ctx.operating_frequency_hz
                .store(dial_frequency, Ordering::Relaxed);
            let previous_anchor = anchor
                .ok()
                .and_then(|mut anchor| anchor.replace((dial_frequency, Instant::now())));
            (old_freq_hz, previous_anchor)
>>>>>>> 321c47c6f143a626262ad93c95829d61583196d3
        };
        if super::is_band_change(old_freq_hz, dial_frequency) {
            info!(
                target: "operator.override",
                "Autonomous band change {} Hz -> {} Hz — tearing down active QSOs",
                old_freq_hz, dial_frequency
            );
            let teardown = ComponentMessage::new(
                ComponentId::Autonomous,
                ComponentId::Qso,
                MessageType::QsoMessage(QsoMessage::BandChanged {
                    previous_hz: old_freq_hz,
                    new_hz: dial_frequency,
                }),
                Instant::now(),
            );
            if let Err(e) = bus.send_message(teardown).await {
                warn!("Autonomous band change: failed to send teardown: {}", e);
            }
            // A band change invalidates any split TX freq.
            if ctx.split_tx_hz.load(Ordering::Relaxed) != 0 {
                let store = super::forward_split_change(
                    bus,
                    ComponentId::Autonomous,
                    &ctx.split_tx_hz,
                    false,
                    0,
                )
                .await;
                // Push authoritative split state to the TUI chip via the
                // message bus (Autonomous → Tui relay).
                let split_clr_tui = ComponentMessage::new(
                    ComponentId::Autonomous,
                    ComponentId::Tui,
                    MessageType::SplitStatus { tx_hz: store },
                    Instant::now(),
                );
                let _ = bus.send_message(split_clr_tui).await;
                super::remote_gateway::relay_to_gateway(
                    bus,
                    &ctx.display_feed_enabled,
                    ComponentId::Autonomous,
                    MessageType::SplitStatus { tx_hz: store },
                )
                .await;
            }
        }
        let msg = ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Hamlib,
            MessageType::RigControl(RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: dial_frequency,
            }),
            Instant::now(),
        );
        let delivered = bus.send_message_checked(msg).await.unwrap_or_else(|e| {
            warn!("Failed to send ChangeBand: {}", e);
            false
        });
<<<<<<< HEAD
        let refused = !delivered && bus.has_rig_route();
        bus.mode_dial.settle_qsy(
            &ctx.last_freq_command,
            &ctx.operating_frequency_hz,
            stamp,
            previous_anchor,
            old_freq_hz,
            refused,
        );
        if refused {
=======
        if !delivered && bus.has_rig_route() {
            let anchor = ctx.last_freq_command.lock();
            // Only undo our own store: a dial the Hamlib poll read in the
            // meantime stays.
            let _ = ctx.operating_frequency_hz.compare_exchange(
                dial_frequency,
                old_freq_hz,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
            if let Ok(mut anchor) = anchor {
                *anchor = previous_anchor;
            }
>>>>>>> 321c47c6f143a626262ad93c95829d61583196d3
            warn!(
                "Autonomous band hop to {} Hz: SetFrequency was not delivered to Hamlib",
                dial_frequency
            );
            return BandHopOutcome::Waiting(reason.waiting_text("rig command was not delivered"));
        }
        old_freq_hz
    };
    super::tx::emit_diagnostic_full(
        bus,
        ComponentId::Autonomous,
        "qso.autonomous",
        pancetta_core::DiagnosticLevel::Info,
        reason.why_text(),
        None,
        None,
    )
    .await;
    BandHopOutcome::Moved {
        previous_hz: old_freq_hz,
        dial_hz: dial_frequency,
    }
}
