//! PAN-385 AC17: the hop executor waits while keyed or mid-exchange (and,
//! PAN-447, while Fox mode is on), and otherwise tears down, retunes and
//! says why.

use super::*;
use crossbeam_channel::Receiver;
use pancetta_core::DiagnosticLevel;
use std::time::Duration;

const FROM_HZ: u64 = 14_074_000;
const TO_HZ: u64 = 18_100_000;
const AC1_TEXT: &str = "Band hop 20m -> 17m: needed activity; 2 needed entities spotted on 17m, \
                        0 on 20m; no needed caller heard on 20m for 10 min";

struct Harness {
    ctx: BandHopCtx,
    qso_rx: Receiver<ComponentMessage>,
    hamlib_rx: Receiver<ComponentMessage>,
    tui_rx: Receiver<ComponentMessage>,
}

async fn harness(ptt_active: bool, active_is_ft4: bool) -> Harness {
    let bus = MessageBus::new(64).unwrap();
    let (_, qso_rx) = bus.create_channel(ComponentId::Qso).await.unwrap();
    let (_, hamlib_rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    let (_, tui_rx) = bus.create_channel(ComponentId::Tui).await.unwrap();
    Harness {
        ctx: BandHopCtx {
            bus,
            operating_frequency_hz: Arc::new(AtomicU64::new(FROM_HZ)),
            last_freq_command: Arc::new(std::sync::Mutex::new(None)),
            split_tx_hz: Arc::new(AtomicU64::new(0)),
            display_feed_enabled: Arc::new(AtomicBool::new(false)),
            ptt_active: Arc::new(AtomicBool::new(ptt_active)),
            ptt_sync_gate: Arc::new(tokio::sync::Mutex::new(())),
            qso_transition_gate: Arc::new(tokio::sync::Mutex::new(())),
            active_is_ft4,
            fox_mode: Arc::new(AtomicBool::new(false)),
        },
        qso_rx,
        hamlib_rx,
        tui_rx,
    }
}

/// The AC1 needed-activity reason, 20m -> 17m.
fn ac1_reason() -> pancetta_qso::BandHopReason {
    pancetta_qso::BandHopReason::NeededActivity {
        from: Some(Band::Band20m),
        to: Band::Band17m,
        to_needed: 2,
        to_atno: 0,
        from_needed: 0,
        idle_mins: 10,
        grey_line: None,
    }
}

async fn manager_with_partners(partners: &[&str]) -> Option<pancetta_qso::QsoManager> {
    let manager = pancetta_qso::QsoManager::new(pancetta_qso::QsoManagerConfig {
        our_callsign: "W1AW".into(),
        ..Default::default()
    });
    manager.start().await.unwrap();
    for (i, call) in partners.iter().enumerate() {
        manager
            .respond_to_caller(
                (*call).into(),
                1200.0 + 300.0 * i as f64,
                None,
                pancetta_core::ResponseStep::Report,
                Some(-10.0),
                None,
                None,
                false,
                None,
            )
            .await
            .unwrap();
    }
    Some(manager)
}

fn drain(rx: &Receiver<ComponentMessage>) -> Vec<ComponentMessage> {
    rx.try_iter().collect()
}

fn set_freqs(msgs: &[ComponentMessage]) -> Vec<u64> {
    msgs.iter()
        .filter_map(|m| match m.message_type {
            MessageType::RigControl(RigControlMessage::SetFrequency { vfo: 0, frequency }) => {
                Some(frequency)
            }
            _ => None,
        })
        .collect()
}

fn assert_sent_nothing(h: &Harness) {
    assert!(drain(&h.qso_rx).is_empty(), "no BandChanged");
    assert!(drain(&h.hamlib_rx).is_empty(), "no SetFrequency");
    assert!(drain(&h.tui_rx).is_empty(), "no Tui message");
    assert_eq!(
        h.ctx.operating_frequency_hz.load(Ordering::Relaxed),
        FROM_HZ
    );
    assert!(h.ctx.last_freq_command.lock().unwrap().is_none());
}

#[tokio::test]
async fn reply_applied_while_the_hop_waits_for_the_qso_task_holds_the_hop() {
    let h = harness(false, false).await;
    let manager = manager_with_partners(&[]).await.unwrap();
    manager.start_cq(1500.0, None, false, None).await.unwrap();
    let held = h.ctx.qso_transition_gate.clone().lock_owned().await;
    let ctx = h.ctx.clone();
    let hop_manager = manager.clone();
    let hop = tokio::spawn(async move {
        execute_band_hop(&ctx, TO_HZ, &ac1_reason(), Some(hop_manager)).await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!hop.is_finished());
    assert_sent_nothing(&h);
    manager
        .process_message(
            pancetta_qso::states::MessageType::CqResponse {
                calling_station: "W1AW".into(),
                responding_station: "K1ABC".into(),
                grid: Some("FN42".into()),
            },
            "W1AW K1ABC FN42".into(),
            1500.0,
            Some(-10.0),
        )
        .await
        .unwrap();
    drop(held);
    assert_eq!(
        hop.await.unwrap(),
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: QSO with K1ABC in progress".into())
    );
    assert_sent_nothing(&h);
}

#[tokio::test]
async fn qso_task_holding_the_gate_too_long_makes_the_hop_wait() {
    let h = harness(false, false).await;
    let _held = h.ctx.qso_transition_gate.lock().await;
    let started = Instant::now();
    let outcome = tokio::time::timeout(
        QSO_TRANSITION_WAIT + Duration::from_secs(1),
        execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None),
    )
    .await
    .expect("hop times out within two seconds");
    assert!(started.elapsed() >= QSO_TRANSITION_WAIT);
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: QSO update in progress".into())
    );
    assert_sent_nothing(&h);
}

#[tokio::test]
async fn unkeyed_idle_hop_tears_down_then_retunes_and_reports_why() {
    let h = harness(false, false).await;
    let reason = ac1_reason();
    assert_eq!(reason.why_text(), AC1_TEXT);

    let outcome = execute_band_hop(&h.ctx, TO_HZ, &reason, None).await;

    assert_eq!(
        outcome,
        BandHopOutcome::Moved {
            previous_hz: FROM_HZ,
            dial_hz: TO_HZ
        }
    );
    let qso = drain(&h.qso_rx);
    assert_eq!(qso.len(), 1, "qso={qso:?}");
    let teardown = &qso[0];
    assert!(matches!(
        teardown.message_type,
        MessageType::QsoMessage(QsoMessage::BandChanged {
            previous_hz: FROM_HZ,
            new_hz: TO_HZ
        })
    ));
    let hamlib = drain(&h.hamlib_rx);
    assert_eq!(set_freqs(&hamlib), vec![TO_HZ]);
    // The teardown goes out before the retune.
    assert!(
        teardown.id < hamlib[0].id,
        "BandChanged must precede SetFrequency"
    );
    assert_eq!(h.ctx.operating_frequency_hz.load(Ordering::Relaxed), TO_HZ);
    let anchor = h.ctx.last_freq_command.lock().unwrap().expect("C9 anchor");
    assert_eq!(anchor.0, TO_HZ);
    let diagnostics: Vec<_> = drain(&h.tui_rx)
        .into_iter()
        .filter_map(|m| match m.message_type {
            MessageType::DiagnosticEvent {
                target,
                level,
                text,
                qso_id,
                callsign,
            } => Some((target, level, text, qso_id, callsign)),
            _ => None,
        })
        .collect();
    assert_eq!(
        diagnostics,
        vec![(
            "qso.autonomous",
            DiagnosticLevel::Info,
            AC1_TEXT.to_string(),
            None,
            None
        )]
    );
}

#[tokio::test]
async fn keyed_rig_waits_and_sends_nothing() {
    let h = harness(true, false).await;

    let outcome = execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None).await;

    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: rig is keyed".into())
    );
    assert_sent_nothing(&h);

    // A key-down mid-enqueue (manual PTT / tune) counts as keyed too.
    let h = harness(false, false).await;
    h.ctx.bus.gain_tx_gate.store(2, Ordering::Release);
    let outcome = execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None).await;
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: rig is keyed".into())
    );
    assert_sent_nothing(&h);
}

#[tokio::test]
async fn exchange_in_progress_waits_and_sends_nothing() {
    let h = harness(false, false).await;

    let outcome = execute_band_hop(
        &h.ctx,
        TO_HZ,
        &ac1_reason(),
        manager_with_partners(&["K1ABC"]).await,
    )
    .await;
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: QSO with K1ABC in progress".into())
    );
    assert_sent_nothing(&h);

    let outcome = execute_band_hop(
        &h.ctx,
        TO_HZ,
        &ac1_reason(),
        manager_with_partners(&["K1ABC", "DL1XYZ"]).await,
    )
    .await;
    match outcome {
        BandHopOutcome::Waiting(text) => {
            assert!(text.ends_with("2 QSOs in progress"), "{text}");
            assert_eq!(text, "Band hop 20m -> 17m waiting: 2 QSOs in progress");
        }
        other => panic!("expected Waiting, got {other:?}"),
    }
    assert_sent_nothing(&h);
}

#[tokio::test]
async fn fox_mode_waits_and_sends_nothing() {
    // PAN-447: a Fox CQ in CallingCq is not an exchange, so Fox mode holds
    // the hop on its own, before any exchange or keyed check.
    let h = harness(false, false).await;
    h.ctx.fox_mode.store(true, Ordering::Relaxed);

    let outcome = execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None).await;
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: Fox mode is on".into())
    );
    assert_sent_nothing(&h);

    // Fox mode wins over a running exchange.
    let outcome = execute_band_hop(
        &h.ctx,
        TO_HZ,
        &ac1_reason(),
        manager_with_partners(&["K1ABC"]).await,
    )
    .await;
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: Fox mode is on".into())
    );
    assert_sent_nothing(&h);

    // Once Fox mode ends, the same hop goes ahead.
    h.ctx.fox_mode.store(false, Ordering::Relaxed);
    let outcome = execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None).await;
    assert_eq!(
        outcome,
        BandHopOutcome::Moved {
            previous_hz: FROM_HZ,
            dial_hz: TO_HZ
        }
    );
}

#[tokio::test]
async fn held_ptt_sync_gate_waits_without_blocking() {
    // A held gate is a key-down under way: the hop returns at once, sends
    // nothing, and the next slot re-reads the exchange snapshot instead of
    // retuning on this one after the gate opens (a partner may answer while
    // the gate is held).
    let h = harness(false, false).await;
    let held = h.ctx.ptt_sync_gate.clone().lock_owned().await;
    let outcome = tokio::time::timeout(
        Duration::from_secs(1),
        execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None),
    )
    .await
    .expect("the hop never waits on ptt_sync_gate");
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: rig is keyed".into())
    );
    assert_sent_nothing(&h);

    // A partner answered while the gate was held: the retry sees it.
    drop(held);
    let outcome = execute_band_hop(
        &h.ctx,
        TO_HZ,
        &ac1_reason(),
        manager_with_partners(&["K1ABC"]).await,
    )
    .await;
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting("Band hop 20m -> 17m waiting: QSO with K1ABC in progress".into())
    );
    assert_sent_nothing(&h);

    // With the gate free and no exchange, the hop runs.
    assert!(matches!(
        execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None).await,
        BandHopOutcome::Moved { dial_hz: TO_HZ, .. }
    ));
    assert_eq!(set_freqs(&drain(&h.hamlib_rx)), vec![TO_HZ]);
}

#[tokio::test]
async fn undelivered_set_frequency_restores_the_dial_and_waits() {
    let h = harness(false, false).await;
    // Saturate the registered Hamlib route.
    let mut filled = 0;
    loop {
        let msg = ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Hamlib,
            MessageType::RigControl(RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: FROM_HZ,
            }),
            Instant::now(),
        );
        if !h.ctx.bus.send_message_checked(msg).await.unwrap() {
            break;
        }
        filled += 1;
        assert!(filled < 100_000, "the Hamlib channel never filled");
    }
    let outcome = execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None).await;
    assert_eq!(
        outcome,
        BandHopOutcome::Waiting(
            "Band hop 20m -> 17m waiting: rig command was not delivered".into()
        )
    );
    assert_eq!(
        h.ctx.operating_frequency_hz.load(Ordering::Relaxed),
        FROM_HZ,
        "the dial is restored"
    );
    assert!(
        h.ctx.last_freq_command.lock().unwrap().is_none(),
        "the C9 anchor is restored"
    );
    assert!(
        drain(&h.tui_rx)
            .iter()
            .all(|m| !matches!(m.message_type, MessageType::DiagnosticEvent { .. })),
        "no Why line for a hop that did not happen"
    );
    let queued = drain(&h.hamlib_rx);
    assert_eq!(queued.len(), filled);
    assert!(set_freqs(&queued).iter().all(|f| *f == FROM_HZ));
}

#[test]
fn exchange_waiting_text_names_the_partners() {
    assert_eq!(exchange_waiting_text(&ac1_reason(), &[]), None);
    assert_eq!(
        exchange_waiting_text(&ac1_reason(), &["K1ABC".to_string()]).as_deref(),
        Some("Band hop 20m -> 17m waiting: QSO with K1ABC in progress")
    );
    assert_eq!(
        exchange_waiting_text(&ac1_reason(), &["K1ABC".to_string(), "DL1XYZ".to_string()])
            .as_deref(),
        Some("Band hop 20m -> 17m waiting: 2 QSOs in progress")
    );
}

#[test]
fn hop_hold_text_prefers_fox_mode() {
    let reason = ac1_reason();
    let fox = Some("Band hop 20m -> 17m waiting: Fox mode is on");
    assert_eq!(hop_hold_text(&reason, true, &[]).as_deref(), fox);
    assert_eq!(
        hop_hold_text(&reason, true, &["K1ABC".to_string()]).as_deref(),
        fox
    );
    for exchanges in [
        vec![],
        vec!["K1ABC".to_string()],
        vec!["K1ABC".to_string(), "DL1XYZ".to_string()],
    ] {
        assert_eq!(
            hop_hold_text(&reason, false, &exchanges),
            exchange_waiting_text(&reason, &exchanges)
        );
    }
    assert_eq!(hop_hold_text(&reason, false, &[]), None);
}

#[tokio::test]
async fn ft4_mode_hops_to_the_ft4_dial() {
    let h = harness(false, true).await;

    let outcome = execute_band_hop(&h.ctx, TO_HZ, &ac1_reason(), None).await;

    assert_eq!(
        outcome,
        BandHopOutcome::Moved {
            previous_hz: FROM_HZ,
            dial_hz: 18_104_000
        }
    );
    assert_eq!(set_freqs(&drain(&h.hamlib_rx)), vec![18_104_000]);
    assert_eq!(
        h.ctx.operating_frequency_hz.load(Ordering::Relaxed),
        18_104_000
    );
}
