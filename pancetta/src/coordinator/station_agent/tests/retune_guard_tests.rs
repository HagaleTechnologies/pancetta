use super::tests::{at, band_gate_refuses, ctx_with, with_hello, CLIENT_KEY_ID, NOW, SESSION_ID};
use super::*;
use crate::message_bus::{ComponentId, MessageBus, MessageType, RigControlMessage};
use pancetta_protocol::{ServerEvent, ServerFrame};

fn qsy(hz: f64) -> ControlAction {
    ControlAction::Qsy {
        vfo: 0,
        frequency_hz: hz,
    }
}
fn split(enabled: bool, hz: f64) -> ControlAction {
    ControlAction::SetSplit {
        enabled,
        tx_frequency_hz: hz,
    }
}
fn peer() -> ArmContext {
    let mut ctx = ctx_with(true, true);
    with_hello(&mut ctx, CLIENT_KEY_ID, "qsy");
    ctx
}
fn error(out: DispatchOutcome) -> Option<String> {
    let errors: Vec<_> = out
        .sends
        .iter()
        .filter_map(|send| {
            if let ServerFrame::Event {
                event: ServerEvent::Error { component, message },
            } = &send.frame
            {
                assert!(matches!(&send.to, SendTarget::One(id) if id == CLIENT_KEY_ID));
                assert_eq!(component, "stationAgent");
                Some(message.clone())
            } else {
                None
            }
        })
        .collect();
    assert!(errors.len() <= 1);
    if !errors.is_empty() {
        assert_eq!(out.sends.len(), 1);
    }
    errors.into_iter().next()
}

async fn setup() -> (MessageBus, crossbeam_channel::Receiver<ComponentMessage>) {
    let bus = MessageBus::new(64).unwrap();
    let (_, rx) = bus.create_channel(ComponentId::Hamlib).await.unwrap();
    (bus, rx)
}
async fn send(
    ctx: &mut ArmContext,
    bus: &MessageBus,
    action: ControlAction,
    ms: i64,
) -> DispatchOutcome {
    dispatch_action(action, CLIENT_KEY_ID, ctx, bus, SESSION_ID, at(ms)).await
}
fn rig(rx: &mut crossbeam_channel::Receiver<ComponentMessage>) -> RigControlMessage {
    match rx.try_recv().unwrap().message_type {
        MessageType::RigControl(msg) => msg,
        other => panic!("unexpected rig message: {other:?}"),
    }
}

#[tokio::test]
async fn set_split_with_a_zero_tx_frequency_is_refused() {
    let mut ctx = peer();
    let (bus, hamlib) = setup().await;
    let (_, tui) = bus.create_channel(ComponentId::Tui).await.unwrap();
    assert_eq!(error(send(&mut ctx, &bus, split(true, 0.0), NOW).await).unwrap(),
        "setSplit refused — TX frequency 0 Hz is outside this station's tunable range (1800000-440000000 Hz)");
    assert!(hamlib.try_recv().is_err());
    assert!(tui.try_recv().is_err());
    assert_eq!(ctx.split_tx_frequency_hz.load(Ordering::Relaxed), 0);
    let span = crate::coordinator::tx_signal_span_hz(pancetta_ft8::Protocol::Ft8);
    assert!(!band_gate_refuses(&ctx, 14_074_000, 1_500.0, span));
    assert!(!band_gate_refuses(&ctx, 14_074_000, 0.0, 0.0));
    assert_eq!(
        crate::coordinator::tx_rf_for_gate(
            &Arc::new(std::sync::atomic::AtomicU64::new(14_074_000)),
            &ctx.split_tx_frequency_hz,
            1_500.0
        ),
        Some(14_075_500.0)
    );
    assert!(ctx.controller.is_none() && ctx.qso_cleanup_owed.is_none());
}

#[tokio::test]
async fn zero_dials_are_refused_with_a_zero_minimum_and_band_checks_off() {
    let mut config = pancetta_config::FrequencyConfig::default();
    config.limits.min_frequency = 0;
    config.band_plan.edge_warnings = false;
    let mut ctx = peer();
    ctx.retune_limits = RetuneLimits::from_config(&config);
    let (bus, hamlib) = setup().await;
    let (_, tui) = bus.create_channel(ComponentId::Tui).await.unwrap();

    for (action, command, dial) in [
        (qsy(0.0), "setFrequency", "frequency"),
        (split(true, 0.0), "setSplit", "TX frequency"),
    ] {
        let message = error(send(&mut ctx, &bus, action, NOW).await);
        assert_eq!(
            message,
            Some(format!(
                "{command} refused — {dial} 0 Hz is outside this station's tunable range (1-440000000 Hz)"
            ))
        );
    }
    assert!(hamlib.try_recv().is_err());
    assert!(tui.try_recv().is_err());
    assert_eq!(ctx.split_tx_frequency_hz.load(Ordering::Relaxed), 0);
    assert!(ctx.controller.is_none() && ctx.qso_cleanup_owed.is_none());
    assert!(!ctx.retune_throttle.tracks(CLIENT_KEY_ID));
}

#[tokio::test]
async fn set_frequency_to_an_unusable_dial_is_refused() {
    for (hz, display) in [
        (-5.0, "-5"),
        (0.0, "0"),
        (1_799_999.0, "1799999"),
        (440_000_001.0, "440000001"),
        (1.9e19, "19000000000000000000"),
    ] {
        let mut ctx = peer();
        let (bus, hamlib) = setup().await;
        assert_eq!(error(send(&mut ctx,&bus,qsy(hz),NOW).await).unwrap(), format!("setFrequency refused — frequency {display} Hz is outside this station's tunable range (1800000-440000000 Hz)"));
        assert!(hamlib.try_recv().is_err() && ctx.controller.is_none());
    }
    let mut ctx = peer();
    let (bus, hamlib) = setup().await;
    assert_eq!(
        error(send(&mut ctx, &bus, qsy(14_074_000.7), NOW).await).unwrap(),
        "setFrequency refused — frequency 14074000.7 Hz is not a whole number of hertz"
    );
    assert!(hamlib.try_recv().is_err() && ctx.controller.is_none());
}

#[tokio::test]
async fn set_frequency_accepts_dials_inside_the_configured_limits() {
    for hz in [1_800_000, 440_000_000] {
        let mut ctx = peer();
        let (bus, mut rx) = setup().await;
        assert!(error(send(&mut ctx, &bus, qsy(hz as f64), NOW).await).is_none());
        assert!(
            matches!(rig(&mut rx), RigControlMessage::SetFrequency { vfo:0, frequency } if frequency == hz)
        );
    }
    let mut cfg = pancetta_config::FrequencyConfig::default();
    cfg.limits.min_frequency = 7_000_000;
    cfg.limits.max_frequency = 7_300_000;
    let mut ctx = peer();
    ctx.retune_limits = RetuneLimits::from_config(&cfg);
    let (bus, mut rx) = setup().await;
    assert!(error(send(&mut ctx, &bus, qsy(7_074_000.0), NOW).await).is_none());
    assert!(matches!(
        rig(&mut rx),
        RigControlMessage::SetFrequency {
            frequency: 7_074_000,
            ..
        }
    ));
    assert_eq!(error(send(&mut ctx,&bus,qsy(14_074_000.0),NOW).await).unwrap(), "setFrequency refused — frequency 14074000 Hz is outside this station's tunable range (7000000-7300000 Hz)");
}

#[tokio::test]
async fn set_split_outside_the_band_plan_is_refused() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    assert_eq!(
        error(send(&mut ctx, &bus, split(true, 15_000_000.0), NOW).await).unwrap(),
        "setSplit refused — TX frequency 15000000 Hz is outside the configured amateur band plan"
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(ctx.split_tx_frequency_hz.load(Ordering::Relaxed), 0);
    assert!(error(send(&mut ctx, &bus, split(true, 14_080_000.0), NOW).await).is_none());
    assert!(matches!(
        rig(&mut rx),
        RigControlMessage::SetSplit {
            enabled: true,
            tx_frequency: 14_080_000
        }
    ));
    assert_eq!(
        ctx.split_tx_frequency_hz.load(Ordering::Relaxed),
        14_080_000
    );
}

#[tokio::test]
async fn set_split_band_plan_check_follows_edge_warnings() {
    let mut cfg = pancetta_config::FrequencyConfig::default();
    cfg.band_plan.edge_warnings = false;
    let mut ctx = peer();
    ctx.retune_limits = RetuneLimits::from_config(&cfg);
    let (bus, mut rx) = setup().await;
    assert!(error(send(&mut ctx, &bus, split(true, 15_000_000.0), NOW).await).is_none());
    assert!(matches!(
        rig(&mut rx),
        RigControlMessage::SetSplit {
            enabled: true,
            tx_frequency: 15_000_000
        }
    ));
    assert_eq!(
        ctx.split_tx_frequency_hz.load(Ordering::Relaxed),
        15_000_000
    );
}

#[tokio::test]
async fn clearing_split_ignores_the_tx_frequency() {
    for hz in [-5.0, 1.9e19] {
        let mut ctx = peer();
        let (bus, mut rx) = setup().await;
        assert!(error(send(&mut ctx, &bus, split(false, hz), NOW).await).is_none());
        assert!(matches!(
            rig(&mut rx),
            RigControlMessage::SetSplit {
                enabled: false,
                tx_frequency: 0
            }
        ));
        assert_eq!(ctx.split_tx_frequency_hz.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn a_burst_of_retunes_is_throttled() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    let dials = [
        1_840_000, 3_573_000, 7_074_000, 10_136_000, 14_074_000, 18_100_000, 21_074_000,
        24_915_000, 28_074_000, 50_313_000,
    ];
    for i in 0..20 {
        let answer = error(
            send(
                &mut ctx,
                &bus,
                qsy(dials[i % 10] as f64),
                NOW + i as i64 * 50,
            )
            .await,
        );
        if i < 2 {
            assert!(answer.is_none());
        } else {
            assert_eq!(
                answer.unwrap(),
                "setFrequency refused — rate limited, retry in 3 s"
            );
        }
    }
    assert!(matches!(
        rig(&mut rx),
        RigControlMessage::SetFrequency {
            frequency: 1_840_000,
            ..
        }
    ));
    assert!(matches!(
        rig(&mut rx),
        RigControlMessage::SetFrequency {
            frequency: 3_573_000,
            ..
        }
    ));
    assert!(rx.try_recv().is_err());
    assert!(error(send(&mut ctx, &bus, qsy(7_074_000.0), NOW + 3000).await).is_none());
    assert!(matches!(
        rig(&mut rx),
        RigControlMessage::SetFrequency {
            frequency: 7_074_000,
            ..
        }
    ));
}

#[tokio::test]
async fn set_frequency_and_set_split_share_one_allowance() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    assert!(error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await).is_none());
    assert!(error(send(&mut ctx, &bus, split(false, 0.0), NOW).await).is_none());
    let _ = rig(&mut rx);
    let _ = rig(&mut rx);
    assert_eq!(
        error(send(&mut ctx, &bus, split(true, 14_080_000.0), NOW).await).unwrap(),
        "setSplit refused — rate limited, retry in 3 s"
    );
    assert!(rx.try_recv().is_err());
    assert_eq!(ctx.split_tx_frequency_hz.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn refused_retunes_spend_no_allowance() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    for _ in 0..5 {
        assert!(error(send(&mut ctx, &bus, qsy(-5.0), NOW).await).is_some());
    }
    ctx.station_activity
        .ptt_active
        .store(true, Ordering::Relaxed);
    assert!(error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await)
        .unwrap()
        .contains("transmitting"));
    ctx.station_activity
        .ptt_active
        .store(false, Ordering::Relaxed);
    for _ in 0..2 {
        assert!(error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await).is_none());
        let _ = rig(&mut rx);
    }
}

#[tokio::test]
async fn a_rate_limited_retune_takes_no_control() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    let (_, _qso_rx) = bus.create_channel(ComponentId::Qso).await.unwrap();
    for _ in 0..2 {
        let _ = send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await;
        let _ = rig(&mut rx);
    }
    flush_qso_cleanup(&mut ctx, &bus).await;
    assert!(ctx.qso_cleanup_owed.is_none());
    let _ = send(&mut ctx, &bus, ControlAction::ReleaseControl, NOW).await;
    assert!(ctx.controller.is_none());
    assert!(error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await)
        .unwrap()
        .contains("rate limited"));
    assert!(rx.try_recv().is_err());
    assert!(ctx.controller.is_none() && ctx.qso_cleanup_owed.is_none());
}

#[tokio::test]
async fn the_retune_allowance_is_per_peer() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    for _ in 0..2 {
        let _ = send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await;
        let _ = rig(&mut rx);
    }
    let _ = send(&mut ctx, &bus, ControlAction::ReleaseControl, NOW).await;
    let other = "other-peer";
    ctx.tx_allow_list.write().unwrap().insert(other.into());
    with_hello(&mut ctx, other, "qsy");
    let out = dispatch_action(qsy(7_074_000.0), other, &mut ctx, &bus, SESSION_ID, at(NOW)).await;
    assert!(out.sends.iter().all(|s| !matches!(
        s.frame,
        ServerFrame::Event {
            event: ServerEvent::Error { .. }
        }
    )));
    assert!(matches!(
        rig(&mut rx),
        RigControlMessage::SetFrequency {
            frequency: 7_074_000,
            ..
        }
    ));
}

#[tokio::test]
async fn a_reconnect_keeps_the_retune_allowance() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    for _ in 0..2 {
        let _ = send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await;
        let _ = rig(&mut rx);
    }
    ctx.peers.clear();
    with_hello(&mut ctx, CLIENT_KEY_ID, "qsy");
    assert!(
        error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW + 100).await)
            .unwrap()
            .contains("rate limited")
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn capability_check_runs_before_the_dial_check() {
    let mut ctx = ctx_with(true, true);
    with_hello(&mut ctx, CLIENT_KEY_ID, "status");
    let (bus, rx) = setup().await;
    for action in [qsy(-5.0), split(true, 0.0)] {
        assert!(send(&mut ctx, &bus, action, NOW).await.sends.is_empty());
    }
    assert!(rx.try_recv().is_err() && ctx.controller.is_none());
}

#[tokio::test]
async fn an_unusable_dial_is_refused_before_the_activity_check() {
    let mut ctx = peer();
    ctx.station_activity
        .ptt_active
        .store(true, Ordering::Relaxed);
    let (bus, rx) = setup().await;
    assert!(error(send(&mut ctx, &bus, qsy(-5.0), NOW).await)
        .unwrap()
        .contains("frequency -5 Hz"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn retune_throttle_allows_two_then_one_every_three_seconds() {
    let mut throttle = RetuneThrottle::default();
    let t = std::time::Instant::now();
    assert_eq!(throttle.take("a", t), RetuneVerdict::Allowed);
    assert_eq!(throttle.take("a", t), RetuneVerdict::Allowed);
    assert_eq!(
        throttle.take("a", t),
        RetuneVerdict::Limited {
            retry_after: Duration::from_secs(3),
            first_in_run: true
        }
    );
    assert_eq!(
        throttle.take("a", t + Duration::from_millis(2999)),
        RetuneVerdict::Limited {
            retry_after: Duration::from_millis(1),
            first_in_run: false
        }
    );
    assert_eq!(
        throttle.take("a", t + Duration::from_secs(3)),
        RetuneVerdict::Allowed
    );
    let late = t + Duration::from_secs(20);
    assert_eq!(throttle.take("a", late), RetuneVerdict::Allowed);
    assert_eq!(throttle.take("a", late), RetuneVerdict::Allowed);
    assert!(matches!(
        throttle.take("a", late),
        RetuneVerdict::Limited { .. }
    ));
}
#[test]
fn retune_throttle_flags_only_the_first_refusal_in_a_run() {
    let mut throttle = RetuneThrottle::default();
    let t = std::time::Instant::now();
    for _ in 0..2 {
        assert_eq!(throttle.take("a", t), RetuneVerdict::Allowed);
    }
    assert!(matches!(
        throttle.take("a", t),
        RetuneVerdict::Limited {
            first_in_run: true,
            ..
        }
    ));
    assert!(matches!(
        throttle.take("a", t),
        RetuneVerdict::Limited {
            first_in_run: false,
            ..
        }
    ));
}
#[test]
fn retune_throttle_tolerates_an_earlier_sample() {
    let mut throttle = RetuneThrottle::default();
    let t = std::time::Instant::now();
    for _ in 0..2 {
        assert_eq!(throttle.take("a", t), RetuneVerdict::Allowed);
    }
    assert!(matches!(
        throttle.take("a", t - Duration::from_secs(1)),
        RetuneVerdict::Limited { .. }
    ));
}
#[test]
fn retune_limits_come_from_rig_frequency_config() {
    let cfg = pancetta_config::FrequencyConfig::default();
    let limits = RetuneLimits::from_config(&cfg);
    assert_eq!(
        limits.usable_dial("frequency", cfg.limits.min_frequency as f64),
        Ok(cfg.limits.min_frequency)
    );
    assert_eq!(
        limits.usable_dial("frequency", cfg.limits.max_frequency as f64),
        Ok(cfg.limits.max_frequency)
    );
    assert_eq!(
        RetuneLimits::default().usable_dial("frequency", 14_074_000.0),
        limits.usable_dial("frequency", 14_074_000.0)
    );
}

#[tokio::test]
async fn an_evicted_peer_drops_its_retune_allowance() {
    let mut ctx = peer();
    let (bus, mut rx) = setup().await;
    assert!(error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await).is_none());
    let _ = rig(&mut rx);
    assert!(ctx.retune_throttle.tracks(CLIENT_KEY_ID));
    let identity = AgentIdentity::generate();
    let ws = super::tests::scripted_ws_for_peer_down(&identity, CLIENT_KEY_ID);
    let mut session =
        MultiPeerSession::new(ws, &identity, ctx.tx_allow_list.read().unwrap().clone());
    ctx.tx_allow_list.write().unwrap().remove(CLIENT_KEY_ID);
    ctx.authz_generation.fetch_add(1, Ordering::Release);
    reconcile_authorizations(&mut ctx, &mut session, at(NOW));
    assert!(!ctx.retune_throttle.tracks(CLIENT_KEY_ID));
}

#[tokio::test]
async fn a_revoked_disconnected_peer_drops_its_retune_allowance() {
    for relay_reconnect in [false, true] {
        let mut ctx = peer();
        let (bus, rx) = setup().await;
        assert!(error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await).is_none());
        let _ = rx.try_recv().unwrap();
        assert!(ctx.retune_throttle.tracks(CLIENT_KEY_ID));
        ctx.peers.remove(CLIENT_KEY_ID);
        ctx.controller = None;
        let still_admitted = "still-admitted";
        ctx.tx_allow_list
            .write()
            .unwrap()
            .insert(still_admitted.into());
        assert_eq!(
            ctx.retune_throttle.take(still_admitted, at(NOW).monotonic),
            RetuneVerdict::Allowed
        );

        let identity = AgentIdentity::generate();
        let ws = super::tests::scripted_ws_for_peer_down(&identity, CLIENT_KEY_ID);
        let allow_before_revocation = ctx.tx_allow_list.read().unwrap().clone();
        ctx.tx_allow_list.write().unwrap().remove(CLIENT_KEY_ID);
        ctx.authz_generation.fetch_add(1, Ordering::Release);

        if relay_reconnect {
            ctx.shutdown.store(true, Ordering::Release);
            run_one_session(
                ws,
                &identity,
                &mut ctx,
                &bus,
                &mut None,
                Duration::from_secs(1),
            )
            .await;
        } else {
            let mut session = MultiPeerSession::new(ws, &identity, allow_before_revocation);
            reconcile_authorizations(&mut ctx, &mut session, at(NOW));
        }

        assert!(
            !ctx.retune_throttle.tracks(CLIENT_KEY_ID),
            "revoked peer remained tracked (relay reconnect: {relay_reconnect})"
        );
        assert!(ctx.retune_throttle.tracks(still_admitted));
    }
}

#[tokio::test]
async fn retune_retry_text_rounds_up_to_whole_seconds() {
    let mut ctx = peer();
    let (bus, rx) = setup().await;
    for _ in 0..2 {
        assert!(error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW).await).is_none());
        let _ = rx.try_recv().unwrap();
    }
    let mut fractional_sample = at(NOW + 999);
    fractional_sample.monotonic += Duration::from_micros(500);
    assert_eq!(
        error(
            dispatch_action(
                qsy(14_074_000.0),
                CLIENT_KEY_ID,
                &mut ctx,
                &bus,
                SESSION_ID,
                fractional_sample,
            )
            .await
        )
        .unwrap(),
        "setFrequency refused — rate limited, retry in 3 s"
    );
    assert_eq!(
        error(send(&mut ctx, &bus, qsy(14_074_000.0), NOW + 2999).await).unwrap(),
        "setFrequency refused — rate limited, retry in 1 s"
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_widened_limit_cannot_saturate_a_remote_dial() {
    let mut cfg = pancetta_config::FrequencyConfig::default();
    cfg.limits.max_frequency = u64::MAX;
    let limits = RetuneLimits::from_config(&cfg);
    assert!(limits.usable_dial("frequency", u64::MAX as f64).is_err());
}
