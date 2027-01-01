//! PAN-650: Shift+Q (`emergency_stop`) sends PTT-off at once whenever the
//! keyed level (`spot_call::rig_is_keyed`) reads keyed, so a manual `p`
//! key-down drops to receive without waiting for the 14 s PTT safety
//! watchdog, and the TX badge follows.
//!
//! PAN-666: `h` (`halt_current_tx`) and `g` landing on Disabled
//! (`cycle_tx_policy`) take the same unkey through the shared
//! `unkey_if_keyed` and `report_unkey`, and show the same warning when rig
//! control does not accept the PTT-off.

use super::*;
use crate::message_bus::{MessageBus, QsoMessage, RigControlMessage};
use std::sync::atomic::{AtomicBool, AtomicU8};

struct Fixture {
    ctx: TxPolicyCmdCtx,
    hamlib: Option<crossbeam_channel::Receiver<ComponentMessage>>,
    tui_bus: crossbeam_channel::Receiver<ComponentMessage>,
    tui: crossbeam_channel::Receiver<pancetta_tui::tui_runner::TuiMessage>,
    qso: crossbeam_channel::Receiver<ComponentMessage>,
}

/// The emergency-stop context over a fresh bus with `Qso` and `Tui` routes,
/// and a `Hamlib` route only when `hamlib_route` is set (no route: every
/// PTT command comes back `Dropped`). The halt handles share the ctx's own
/// policy and abort atomics, as in production.
async fn fixture(hamlib_route: bool) -> Fixture {
    let bus = MessageBus::new(32).unwrap();
    let (_, qso) = bus.create_channel(ComponentId::Qso).await.unwrap();
    let (_, tui_bus) = bus.create_channel(ComponentId::Tui).await.unwrap();
    let hamlib = if hamlib_route {
        Some(bus.create_channel(ComponentId::Hamlib).await.unwrap().1)
    } else {
        None
    };
    let (tui_tx, tui) = crossbeam_channel::bounded(1000);
    let tx_policy = Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8()));
    let abort_current_tx = Arc::new(AtomicBool::new(false));
    let tx_halt = super::super::tx_halt::TxHaltHandles {
        abort_current_tx: abort_current_tx.clone(),
        autonomous_enabled: Arc::new(AtomicBool::new(true)),
        tx_policy: tx_policy.clone(),
        vox_halt_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    };
    let ctx = TxPolicyCmdCtx {
        bus,
        display_feed_enabled: Arc::new(AtomicBool::new(false)),
        tx_policy,
        abort_current_tx,
        tx_halt,
        ptt_active: Arc::new(AtomicBool::new(false)),
        cq_active: Arc::new(AtomicBool::new(true)),
        tune_until: Arc::new(tokio::sync::RwLock::new(Some(tokio::time::Instant::now()))),
        calibration_until: Arc::new(tokio::sync::RwLock::new(None)),
        tui_msg_tx: tui_tx,
    };
    Fixture {
        ctx,
        hamlib,
        tui_bus,
        tui,
        qso,
    }
}

fn ptt_states(f: &Fixture) -> Vec<bool> {
    f.hamlib
        .as_ref()
        .expect("fixture built with a Hamlib route")
        .try_iter()
        .filter_map(|m| match m.message_type {
            MessageType::RigControl(RigControlMessage::SetPtt { state }) => Some(state),
            _ => None,
        })
        .collect()
}

fn tx_status_edges(f: &Fixture) -> Vec<bool> {
    f.tui_bus
        .try_iter()
        .filter_map(|m| match m.message_type {
            MessageType::TxStatus { active } => Some(active),
            _ => None,
        })
        .collect()
}

fn status_updates(f: &Fixture) -> Vec<(String, String, pancetta_core::DiagnosticLevel)> {
    f.tui
        .try_iter()
        .filter_map(|m| match m {
            pancetta_tui::tui_runner::TuiMessage::StatusUpdate {
                component,
                status,
                level,
            } => Some((component, status, level)),
            _ => None,
        })
        .collect()
}

fn cancel_all_sent(f: &Fixture) -> bool {
    f.qso.try_iter().any(|m| {
        matches!(
            m.message_type,
            MessageType::QsoMessage(QsoMessage::CancelAllQsos)
        )
    })
}

fn stop_cq_sent(f: &Fixture) -> bool {
    f.qso
        .try_iter()
        .any(|m| matches!(m.message_type, MessageType::QsoMessage(QsoMessage::StopCq)))
}

/// The halt effects Shift+Q keeps whether or not it unkeyed anything.
fn assert_halted(f: &Fixture, row: &str) {
    assert_eq!(
        pancetta_core::TxPolicy::from_u8(f.ctx.tx_policy.load(Ordering::Acquire)),
        pancetta_core::TxPolicy::Disabled,
        "{row}: policy"
    );
    assert!(
        f.ctx.abort_current_tx.load(Ordering::Acquire),
        "{row}: abort"
    );
    assert!(
        !f.ctx.tx_halt.autonomous_enabled.load(Ordering::Acquire),
        "{row}: autonomous off"
    );
    assert!(cancel_all_sent(f), "{row}: CancelAllQsos");
}

/// AC2: one PTT-off to Hamlib whenever the keyed level reads keyed (a manual
/// key-down on bit 1, a worker frame on `ptt_active`, a key-down mid-enqueue
/// on bits 2+), none when it does not (gate 0, or a receive-gain transition
/// on bit 0 alone), and the halt holds in every row.
#[tokio::test]
async fn emergency_stop_sends_ptt_off_only_when_keyed() {
    let rows: [(u64, bool, bool); 5] = [
        (0, false, false),
        (2, false, true),
        (0, true, true),
        (1, false, false),
        (4, false, true),
    ];
    for (gate, ptt_active, expect_ptt_off) in rows {
        let row = format!("gain_tx_gate {gate}, ptt_active {ptt_active}");
        let f = fixture(true).await;
        f.ctx.bus.gain_tx_gate.store(gate, Ordering::Release);
        f.ctx.ptt_active.store(ptt_active, Ordering::Release);

        super::emergency_stop(&f.ctx).await;

        let want: Vec<bool> = if expect_ptt_off { vec![false] } else { vec![] };
        assert_eq!(ptt_states(&f), want, "{row}: SetPtt sent");
        assert_halted(&f, &row);
    }
}

/// AC3: an enqueued PTT-off sends the TUI the same `TxStatus { active: false }`
/// edge a second `p` press sends, so the badge clears at once, and no status
/// line. Not keyed, no edge.
#[tokio::test]
async fn enqueued_unkey_clears_the_tx_badge_at_once() {
    let f = fixture(true).await;
    f.ctx.bus.gain_tx_gate.store(2, Ordering::Release);
    super::emergency_stop(&f.ctx).await;
    assert_eq!(ptt_states(&f), vec![false]);
    assert_eq!(tx_status_edges(&f), vec![false]);
    assert!(status_updates(&f).is_empty(), "no status line on success");

    let f = fixture(true).await;
    super::emergency_stop(&f.ctx).await;
    assert!(ptt_states(&f).is_empty());
    assert!(
        tx_status_edges(&f).is_empty(),
        "not keyed: Shift+Q sends no TX edge"
    );
    assert!(status_updates(&f).is_empty());
}

/// AC4: with Hamlib's channel full the PTT-off comes back `Dropped`. Shift+Q
/// still completes the halt, sends no edge (the badge stays lit while the rig
/// reads keyed), and shows a warning that names no watchdog deadline: the
/// watchdog only tries to unkey after 14 s keyed, so the line tells the
/// person to unkey at the rig. The text is pinned here, not read from the
/// constant.
#[tokio::test]
async fn undelivered_unkey_shows_the_watchdog_status() {
    let f = fixture(true).await;
    let mut filled = 0;
    while super::super::tx::send_ptt_command(&f.ctx.bus, ComponentId::Tui, false, || true)
        == crate::message_bus::SendIfOutcome::Enqueued
    {
        filled += 1;
        assert!(filled <= 1000, "Hamlib's channel never filled");
    }
    f.ctx.bus.gain_tx_gate.store(2, Ordering::Release);
    super::emergency_stop(&f.ctx).await;
    assert!(
        tx_status_edges(&f).is_empty(),
        "no edge for a dropped unkey"
    );
    assert_eq!(
        status_updates(&f),
        vec![(
            "TX".to_string(),
            "PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig"
                .to_string(),
            pancetta_core::DiagnosticLevel::Warn,
        )]
    );
    assert_halted(&f, "Hamlib channel full");
}

/// With no Hamlib route nothing ever reached rig control (the route is
/// insert-once) and no watchdog runs. A worker frame on a station without
/// rig control (`ptt_active` set) gets the halt and nothing else: no edge
/// and no warning, as `PttGuard::release` stands down with `NoRig`.
#[tokio::test]
async fn no_rig_route_halts_without_a_warning() {
    let f = fixture(false).await;
    f.ctx.ptt_active.store(true, Ordering::Release);
    super::emergency_stop(&f.ctx).await;
    assert!(tx_status_edges(&f).is_empty(), "no route: no TX edge");
    assert!(status_updates(&f).is_empty(), "no route: no warning");
    assert_halted(&f, "no Hamlib route");
}

/// The Shift+Q text, pinned here rather than read from the constant.
const WATCHDOG_STATUS: &str = "PTT-off was not delivered to rig control. The safety watchdog tries to unkey the rig after 14 s keyed; if it is still transmitting, unkey it at the rig";

/// Fills Hamlib's channel so the next PTT command comes back `Dropped`.
fn fill_hamlib_channel(f: &Fixture) {
    let mut filled = 0;
    while super::super::tx::send_ptt_command(&f.ctx.bus, ComponentId::Tui, false, || true)
        == crate::message_bus::SendIfOutcome::Enqueued
    {
        filled += 1;
        assert!(filled <= 1000, "Hamlib's channel never filled");
    }
}

fn policy(f: &Fixture) -> pancetta_core::TxPolicy {
    pancetta_core::TxPolicy::from_u8(f.ctx.tx_policy.load(Ordering::Acquire))
}

/// PAN-666 AC3: `h` sends one PTT-off to Hamlib whenever the keyed level
/// reads keyed (bit 1, `ptt_active`, bits 2+), none when it does not (gate 0,
/// bit 0 alone). An enqueued PTT-off sends one `TxStatus { active: false }`
/// edge and no status line. In every row `h` keeps its halt: abort set,
/// `StopCq` sent, CQ and tune cleared, and the policy unchanged.
#[tokio::test]
async fn halt_tx_sends_ptt_off_only_when_keyed() {
    let rows: [(u64, bool, bool); 5] = [
        (0, false, false),
        (2, false, true),
        (0, true, true),
        (1, false, false),
        (4, false, true),
    ];
    for (gate, ptt_active, expect_ptt_off) in rows {
        let row = format!("h: gain_tx_gate {gate}, ptt_active {ptt_active}");
        let f = fixture(true).await;
        f.ctx.bus.gain_tx_gate.store(gate, Ordering::Release);
        f.ctx.ptt_active.store(ptt_active, Ordering::Release);

        super::halt_current_tx(&f.ctx).await;

        let want: Vec<bool> = if expect_ptt_off { vec![false] } else { vec![] };
        assert_eq!(ptt_states(&f), want, "{row}: SetPtt sent");
        assert_eq!(tx_status_edges(&f), want, "{row}: TxStatus edges");
        assert!(status_updates(&f).is_empty(), "{row}: no status line");
        assert!(
            f.ctx.abort_current_tx.load(Ordering::Acquire),
            "{row}: abort"
        );
        assert!(stop_cq_sent(&f), "{row}: StopCq");
        assert!(!f.ctx.cq_active.load(Ordering::Acquire), "{row}: cq_active");
        assert!(f.ctx.tune_until.read().await.is_none(), "{row}: tune_until");
        assert_eq!(
            policy(&f),
            pancetta_core::TxPolicy::Full,
            "{row}: policy unchanged"
        );
    }
}

/// PAN-666 AC4: with the rig keyed (bit 1) before each press, `g` sends no
/// PTT-off and no edge on Full → Respond-only or Disabled → Full, and one
/// PTT-off and one `TxStatus { active: false }` edge on Respond-only →
/// Disabled. Each press still shows its `TX policy: <label>` line.
#[tokio::test]
async fn cycle_tx_policy_unkeys_only_on_disabled() {
    let f = fixture(true).await;
    let presses = [
        (pancetta_core::TxPolicy::RespondOnly, false),
        (pancetta_core::TxPolicy::Disabled, true),
        (pancetta_core::TxPolicy::Full, false),
    ];
    for (to, expect_unkey) in presses {
        let row = format!("g -> {}", to.label());
        f.ctx.bus.gain_tx_gate.store(2, Ordering::Release);

        super::cycle_tx_policy(&f.ctx).await;

        assert_eq!(policy(&f), to, "{row}: policy");
        let want: Vec<bool> = if expect_unkey { vec![false] } else { vec![] };
        assert_eq!(ptt_states(&f), want, "{row}: SetPtt sent");
        assert_eq!(tx_status_edges(&f), want, "{row}: TxStatus edges");
        assert_eq!(
            status_updates(&f),
            vec![(
                "TX".to_string(),
                format!("TX policy: {}", to.label()),
                pancetta_core::DiagnosticLevel::Info,
            )],
            "{row}: status line unchanged"
        );
    }
}

/// PAN-666 AC5: with Hamlib's channel full the PTT-off comes back `Dropped`.
/// `h` and `g` (to Disabled) send no edge and show Shift+Q's watchdog
/// warning; for `g` it is the last status line, after `TX policy: DISABLED`.
#[tokio::test]
async fn undelivered_halt_unkey_shows_the_watchdog_status() {
    let warn = (
        "TX".to_string(),
        WATCHDOG_STATUS.to_string(),
        pancetta_core::DiagnosticLevel::Warn,
    );

    let f = fixture(true).await;
    fill_hamlib_channel(&f);
    f.ctx.bus.gain_tx_gate.store(2, Ordering::Release);
    super::halt_current_tx(&f.ctx).await;
    assert!(
        tx_status_edges(&f).is_empty(),
        "h: no edge for a dropped unkey"
    );
    assert_eq!(
        status_updates(&f),
        vec![warn.clone()],
        "h: watchdog warning"
    );
    assert!(f.ctx.abort_current_tx.load(Ordering::Acquire), "h: abort");

    let f = fixture(true).await;
    fill_hamlib_channel(&f);
    f.ctx.bus.gain_tx_gate.store(2, Ordering::Release);
    super::cycle_tx_policy(&f.ctx).await;
    super::cycle_tx_policy(&f.ctx).await;
    assert_eq!(policy(&f), pancetta_core::TxPolicy::Disabled);
    assert!(
        tx_status_edges(&f).is_empty(),
        "g: no edge for a dropped unkey"
    );
    let statuses = status_updates(&f);
    assert_eq!(
        statuses
            .iter()
            .filter(|s| s.2 == pancetta_core::DiagnosticLevel::Warn)
            .count(),
        1,
        "g: one warning, got {statuses:?}"
    );
    assert_eq!(
        statuses.last(),
        Some(&warn),
        "g: the warning is the last status line, got {statuses:?}"
    );
    assert!(
        statuses.iter().any(|s| s.1 == "TX policy: DISABLED"),
        "g: the policy line still shows, got {statuses:?}"
    );
}

/// PAN-666 AC5: with no Hamlib route nothing ever reached rig control, so
/// neither `h` nor `g` landing on Disabled sends an edge or a warning, even
/// with bit 1 set.
#[tokio::test]
async fn halt_without_a_rig_route_shows_nothing() {
    let f = fixture(false).await;
    f.ctx.bus.gain_tx_gate.store(2, Ordering::Release);
    super::halt_current_tx(&f.ctx).await;
    assert!(tx_status_edges(&f).is_empty(), "h, no route: no TX edge");
    assert!(status_updates(&f).is_empty(), "h, no route: no warning");
    assert!(f.ctx.abort_current_tx.load(Ordering::Acquire), "h: abort");

    let f = fixture(false).await;
    f.ctx.bus.gain_tx_gate.store(2, Ordering::Release);
    super::cycle_tx_policy(&f.ctx).await;
    super::cycle_tx_policy(&f.ctx).await;
    assert_eq!(policy(&f), pancetta_core::TxPolicy::Disabled);
    assert!(tx_status_edges(&f).is_empty(), "g, no route: no TX edge");
    assert!(
        status_updates(&f)
            .iter()
            .all(|s| s.2 != pancetta_core::DiagnosticLevel::Warn),
        "g, no route: no warning"
    );
}
