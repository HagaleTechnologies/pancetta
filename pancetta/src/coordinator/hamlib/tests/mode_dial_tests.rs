//! PAN-532: the Hamlib side of a mode-switch retune and the startup dial
//! check, against a connected `MockRig` CAT session.

use super::*;
use pancetta_config::OperatingMode::{Ft4, Ft8};
use pancetta_hamlib::RigControl;

const FT8_20M: u64 = 14_074_000;
const FT4_20M: u64 = 14_080_000;

struct Station {
    bus: MessageBus,
    tui_rx: crossbeam_channel::Receiver<ComponentMessage>,
    gate: tokio::sync::Mutex<()>,
    mode: std::sync::atomic::AtomicU8,
    ptt_active: std::sync::atomic::AtomicBool,
    ptt_on_since: tokio::sync::RwLock<Option<KeyedSince>>,
    shutdown: std::sync::atomic::AtomicBool,
    qsos: std::sync::RwLock<std::collections::HashSet<String>>,
    in_flight: Arc<std::sync::atomic::AtomicU32>,
    epoch: std::sync::atomic::AtomicU64,
    split_tx_hz: std::sync::atomic::AtomicU64,
    pending: std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
    op_freq: std::sync::atomic::AtomicU64,
    last_freq_command: std::sync::Mutex<Option<(u64, Instant)>>,
    requested_at: std::sync::Mutex<Instant>,
}

impl Station {
    async fn new(mode: pancetta_config::OperatingMode) -> Self {
        let bus = MessageBus::new(16).unwrap();
        let (_tx, tui_rx) = bus.create_channel(ComponentId::Tui).await.unwrap();
        Self {
            bus,
            tui_rx,
            gate: tokio::sync::Mutex::new(()),
            mode: std::sync::atomic::AtomicU8::new(mode.as_u8()),
            ptt_active: std::sync::atomic::AtomicBool::new(false),
            ptt_on_since: tokio::sync::RwLock::new(None),
            shutdown: std::sync::atomic::AtomicBool::new(false),
            qsos: std::sync::RwLock::new(Default::default()),
            in_flight: Arc::new(std::sync::atomic::AtomicU32::new(0)),
            epoch: std::sync::atomic::AtomicU64::new(0),
            split_tx_hz: std::sync::atomic::AtomicU64::new(0),
            pending: std::sync::Mutex::new(HashMap::new()),
            op_freq: std::sync::atomic::AtomicU64::new(0),
            last_freq_command: std::sync::Mutex::new(None),
            requested_at: std::sync::Mutex::new(Instant::now()),
        }
    }

    /// Commit a switch to `to` the way the relay does and return its request.
    fn switch(
        &self,
        from: pancetta_config::OperatingMode,
        to: pancetta_config::OperatingMode,
    ) -> super::super::mode_dial::RetuneRequest {
        self.mode.store(to.as_u8(), Ordering::Release);
        *self.requested_at.lock().unwrap() = Instant::now();
        super::super::mode_dial::RetuneRequest {
            from,
            to,
            generation: self.bus.mode_dial.advance(),
        }
    }

    async fn retune(
        &self,
        rig: &dyn RigControl,
        request: super::super::mode_dial::RetuneRequest,
    ) -> super::super::mode_dial::RetuneOutcome {
        let requested_at = *self.requested_at.lock().unwrap();
        retune_for_mode(
            rig,
            request,
            requested_at,
            &self.bus,
            &self.gate,
            &self.mode,
            &self.ptt_active,
            &self.ptt_on_since,
            &self.shutdown,
            &self.qsos,
            &self.in_flight,
            &self.epoch,
            &self.split_tx_hz,
            &self.pending,
            &self.last_freq_command,
            &self.op_freq,
        )
        .await
    }

    fn tui_messages(&self) -> Vec<crate::message_bus::RigControlMessage> {
        std::iter::from_fn(|| self.tui_rx.try_recv().ok())
            .filter_map(|m| match m.message_type {
                MessageType::RigControl(r) => Some(r),
                _ => None,
            })
            .collect()
    }
}

async fn rig_at(hz: u64) -> pancetta_hamlib::MockRig {
    let rig = pancetta_hamlib::MockRig::default();
    rig.connect().await.unwrap();
    rig.set_frequency(pancetta_hamlib::Vfo::Current, hz)
        .await
        .unwrap();
    rig
}

async fn dial(rig: &pancetta_hamlib::MockRig) -> u64 {
    rig.get_frequency(pancetta_hamlib::Vfo::Current)
        .await
        .unwrap()
}

#[tokio::test]
async fn retune_confirmation_wins_over_an_older_poll() {
    for poll_first in [false, true] {
        let station = Station::new(Ft4).await;
        station.op_freq.store(FT4_20M, Ordering::Release);
        let rig = rig_at(FT4_20M).await;
        let old_epoch = station.bus.mode_dial.dial_epoch();
        let old_sample = dial(&rig).await;
        if poll_first {
            assert!(station.bus.mode_dial.publish_poll_dial(
                old_epoch,
                old_sample,
                &station.op_freq,
                || {}
            ));
        }
        let request = station.switch(Ft4, Ft8);
        assert!(matches!(
            station.retune(&rig, request).await,
            super::super::mode_dial::RetuneOutcome::Retuned { to_hz: FT8_20M, .. }
        ));
        if !poll_first {
            assert!(!station.bus.mode_dial.publish_poll_dial(
                old_epoch,
                old_sample,
                &station.op_freq,
                || {}
            ));
        }
        assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
    }

    // The first bump must also invalidate a poll that sampled before the
    // confirmed publication's second bump.
    let station = Station::new(Ft4).await;
    station.op_freq.store(FT4_20M, Ordering::Release);
    station.bus.mode_dial.bump_dial_epoch();
    let between_bumps = station.bus.mode_dial.dial_epoch();
    assert!(station
        .bus
        .mode_dial
        .publish_confirmed_dial(|| publish_retuned_dial(
            &station.last_freq_command,
            Instant::now(),
            &station.bus.mode_dial,
            &station.op_freq,
            [FT4_20M, FT4_20M],
            FT8_20M,
        )));
    assert!(!station.bus.mode_dial.publish_poll_dial(
        between_bumps,
        FT4_20M,
        &station.op_freq,
        || {}
    ));
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
}

#[tokio::test]
async fn fresh_poll_updates_the_dial_after_confirmation() {
    let station = Station::new(Ft4).await;
    let rig = rig_at(FT4_20M).await;
    let request = station.switch(Ft4, Ft8);
    assert!(matches!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Retuned { .. }
    ));
    let fresh_epoch = station.bus.mode_dial.dial_epoch();
    rig.set_frequency(pancetta_hamlib::Vfo::Current, 14_076_000)
        .await
        .unwrap();
    let fresh_sample = dial(&rig).await;
    assert!(station.bus.mode_dial.publish_poll_dial(
        fresh_epoch,
        fresh_sample,
        &station.op_freq,
        || {}
    ));
    assert_eq!(station.op_freq.load(Ordering::Acquire), 14_076_000);
}

/// PAN-550: a poll that read the dial before a confirmed FT4→FT8 retune
/// publishes its sample nowhere — the shared dial, the TUI readback, the
/// gateway feed and the last-seen C9 dial all keep the confirmed value —
/// while a poll begun after the confirmation still reports a front-panel
/// tune, with either display-feed setting.
#[tokio::test]
async fn rejected_dial_poll_does_not_reach_frequency_consumers() {
    for feed_enabled in [true, false] {
        let station = Station::new(Ft4).await;
        let (_, gateway_rx) = station
            .bus
            .create_channel(ComponentId::RemoteGateway)
            .await
            .unwrap();
        let display_feed_enabled = std::sync::atomic::AtomicBool::new(feed_enabled);
        station.op_freq.store(FT4_20M, Ordering::Release);
        let rig = rig_at(FT4_20M).await;
        // The connected poll snapshots the epoch before its CAT read and
        // retains the pre-retune sample.
        let old_epoch = station.bus.mode_dial.dial_epoch();
        let old_sample = dial(&rig).await;

        // The service's switch to FT8 retunes and confirms the standard dial.
        let request = station.switch(Ft4, Ft8);
        let outcome = station.retune(&rig, request).await;
        report_retune_outcome(&station.bus, request, outcome).await;
        assert!(matches!(
            outcome,
            super::super::mode_dial::RetuneOutcome::Retuned { to_hz: FT8_20M, .. }
        ));
        assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
        assert!(matches!(
            station.tui_messages().as_slice(),
            [
                crate::message_bus::RigControlMessage::FrequencyResponse {
                    frequency: FT8_20M,
                    ..
                },
                crate::message_bus::RigControlMessage::ModeDialNotice {
                    mode: Ft8,
                    generation: 1,
                    retuned: Some((FT4_20M, FT8_20M)),
                    warning: None,
                }
            ]
        ));

        // The delayed poll publishes its old sample nowhere.
        let mut last_seen_freq = FT8_20M;
        publish_polled_frequency(
            &station.bus,
            &display_feed_enabled,
            old_epoch,
            &station.op_freq,
            old_sample,
            true,
            &station.mode,
            &station.last_freq_command,
            &mut last_seen_freq,
        )
        .await;
        assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
        assert!(
            station.tui_messages().is_empty(),
            "the stale sample reached the TUI"
        );
        assert!(
            gateway_rx.is_empty(),
            "the stale sample reached the gateway"
        );
        assert_eq!(last_seen_freq, FT8_20M);

        // A poll begun after the confirmation still reports the dial the
        // operator turned to.
        rig.set_frequency(pancetta_hamlib::Vfo::Current, 14_076_000)
            .await
            .unwrap();
        let fresh_epoch = station.bus.mode_dial.dial_epoch();
        let fresh_sample = dial(&rig).await;
        publish_polled_frequency(
            &station.bus,
            &display_feed_enabled,
            fresh_epoch,
            &station.op_freq,
            fresh_sample,
            true,
            &station.mode,
            &station.last_freq_command,
            &mut last_seen_freq,
        )
        .await;
        assert_eq!(station.op_freq.load(Ordering::Acquire), fresh_sample);
        assert_eq!(last_seen_freq, fresh_sample);
        assert_eq!(tui_readbacks(station.tui_messages()), [fresh_sample]);
        if feed_enabled {
            let message = gateway_rx.try_recv().unwrap();
            assert!(
                matches!(
                    super::super::remote_gateway::translate::server_event_from_bus(
                        &message.message_type
                    ),
                    Some(pancetta_protocol::ServerEvent::Frequency {
                        vfo: 0,
                        frequency_hz,
                    }) if frequency_hz == fresh_sample
                ),
                "the gateway frame was {message:?}"
            );
            assert!(gateway_rx.is_empty(), "one frame per admitted poll");
        } else {
            assert!(
                gateway_rx.is_empty(),
                "the disabled feed relayed the admitted poll"
            );
        }
    }
}

/// PAN-550: a rejected real CAT sample can neither issue nor consume the
/// one-shot startup dial warning; the first admitted read still warns once.
#[tokio::test]
async fn rejected_dial_poll_leaves_startup_check_pending() {
    let station = Station::new(Ft8).await;
    let display_feed_enabled = std::sync::atomic::AtomicBool::new(false);
    station.op_freq.store(FT4_20M, Ordering::Release);
    let mut last_seen_freq = FT4_20M;
    let stale_epoch = station.bus.mode_dial.dial_epoch();
    // A confirmed publication advanced the fence after this poll's snapshot.
    station.bus.mode_dial.bump_dial_epoch();

    publish_polled_frequency(
        &station.bus,
        &display_feed_enabled,
        stale_epoch,
        &station.op_freq,
        FT4_20M,
        true,
        &station.mode,
        &station.last_freq_command,
        &mut last_seen_freq,
    )
    .await;
    assert!(
        station.tui_messages().is_empty(),
        "a rejected sample issued the startup warning"
    );

    // The check is still pending: the first admitted real read warns once.
    publish_polled_frequency(
        &station.bus,
        &display_feed_enabled,
        station.bus.mode_dial.dial_epoch(),
        &station.op_freq,
        FT4_20M,
        true,
        &station.mode,
        &station.last_freq_command,
        &mut last_seen_freq,
    )
    .await;
    let msgs = station.tui_messages();
    assert!(
        matches!(
            msgs.as_slice(),
            [
                crate::message_bus::RigControlMessage::FrequencyResponse {
                    frequency: FT4_20M,
                    ..
                },
                crate::message_bus::RigControlMessage::FrequencyResponse {
                    frequency: FT4_20M,
                    ..
                },
                crate::message_bus::RigControlMessage::ModeDialNotice {
                    mode: Ft8,
                    retuned: None,
                    warning: Some(w),
                    ..
                }
            ] if w == "FT4 dial 14.080 MHz. FT8 uses 14.074 MHz on 20m."
        ),
        "{msgs:?}"
    );

    // A later read never warns again.
    publish_polled_frequency(
        &station.bus,
        &display_feed_enabled,
        station.bus.mode_dial.dial_epoch(),
        &station.op_freq,
        FT4_20M,
        true,
        &station.mode,
        &station.last_freq_command,
        &mut last_seen_freq,
    )
    .await;
    assert!(
        matches!(
            station.tui_messages().as_slice(),
            [crate::message_bus::RigControlMessage::FrequencyResponse {
                frequency: FT4_20M,
                ..
            }]
        ),
        "the one-shot startup warning repeated"
    );
}

/// PAN-550: a rejected cross-band sample sends no QSO `BandChanged` and
/// leaves the last-seen dial intact; a fresh unattributed one on that band
/// tears down exactly once.
#[tokio::test]
async fn rejected_cross_band_dial_poll_does_not_notify_qso() {
    let station = Station::new(Ft8).await;
    let (_, qso_rx) = station.bus.create_channel(ComponentId::Qso).await.unwrap();
    let display_feed_enabled = std::sync::atomic::AtomicBool::new(false);
    station.op_freq.store(FT8_20M, Ordering::Release);
    let mut last_seen_freq = FT8_20M;
    let stale_epoch = station.bus.mode_dial.dial_epoch();
    // A confirmed publication advanced the fence after this poll's snapshot.
    assert!(station.bus.mode_dial.publish_confirmed_dial(|| {
        publish_retuned_dial(
            &station.last_freq_command,
            Instant::now(),
            &station.bus.mode_dial,
            &station.op_freq,
            [FT8_20M, FT8_20M],
            FT8_20M,
        )
    }));

    publish_polled_frequency(
        &station.bus,
        &display_feed_enabled,
        stale_epoch,
        &station.op_freq,
        7_074_000,
        true,
        &station.mode,
        &station.last_freq_command,
        &mut last_seen_freq,
    )
    .await;
    assert!(qso_rx.is_empty(), "a rejected sample tore down the QSOs");
    assert_eq!(last_seen_freq, FT8_20M);
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);

    // The fresh unattributed cross-band read tears down exactly once.
    publish_polled_frequency(
        &station.bus,
        &display_feed_enabled,
        station.bus.mode_dial.dial_epoch(),
        &station.op_freq,
        7_074_000,
        true,
        &station.mode,
        &station.last_freq_command,
        &mut last_seen_freq,
    )
    .await;
    assert!(matches!(
        qso_rx.try_recv().unwrap().message_type,
        MessageType::QsoMessage(crate::message_bus::QsoMessage::BandChanged {
            previous_hz: FT8_20M,
            new_hz: 7_074_000,
        })
    ));
    assert_eq!(last_seen_freq, 7_074_000);
    assert_eq!(station.op_freq.load(Ordering::Acquire), 7_074_000);

    // The next poll on the same dial tears down nothing.
    publish_polled_frequency(
        &station.bus,
        &display_feed_enabled,
        station.bus.mode_dial.dial_epoch(),
        &station.op_freq,
        7_074_000,
        true,
        &station.mode,
        &station.last_freq_command,
        &mut last_seen_freq,
    )
    .await;
    assert!(qso_rx.is_empty(), "a duplicate teardown");
}

fn tui_readbacks(messages: Vec<crate::message_bus::RigControlMessage>) -> Vec<u64> {
    messages
        .into_iter()
        .filter_map(|m| match m {
            crate::message_bus::RigControlMessage::FrequencyResponse { frequency, .. } => {
                Some(frequency)
            }
            _ => None,
        })
        .collect()
}

/// PAN-545: a poll accepted its pre-retune sample and has not sent it yet
/// when the retune confirms. The confirmation waits, so the TUI gets the old
/// readback first and the confirmed dial last. Paused time lets the retune's
/// simulated CAT delays run to its confirmation inside the poll's one second.
#[tokio::test(start_paused = true)]
async fn retune_confirmation_waits_for_an_accepted_poll_readback() {
    let station = Station::new(Ft4).await;
    station.op_freq.store(FT4_20M, Ordering::Release);
    let rig = rig_at(FT4_20M).await;
    let old_epoch = station.bus.mode_dial.dial_epoch();
    let old_sample = dial(&rig).await;
    // The poll's side of `publish_polled_frequency`, paused before its sends.
    let delivery = station.bus.mode_dial.dial_delivery().await;
    assert!(station.bus.mode_dial.publish_poll_dial(
        old_epoch,
        old_sample,
        &station.op_freq,
        || {}
    ));
    let request = station.switch(Ft4, Ft8);

    let retune = async {
        let outcome = station.retune(&rig, request).await;
        report_retune_outcome(&station.bus, request, outcome).await;
        outcome
    };
    let poll = async {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert_eq!(
            station.op_freq.load(Ordering::Acquire),
            old_sample,
            "the confirmation was published before the accepted poll's readback"
        );
        assert!(
            station.tui_messages().is_empty(),
            "the confirmation reached the TUI before the accepted poll's readback"
        );
        station
            .bus
            .send_message(ComponentMessage::new(
                ComponentId::Hamlib,
                ComponentId::Tui,
                MessageType::RigControl(crate::message_bus::RigControlMessage::FrequencyResponse {
                    vfo: 0,
                    frequency: old_sample,
                }),
                Instant::now(),
            ))
            .await
            .unwrap();
        drop(delivery);
    };
    let (outcome, ()) = tokio::join!(retune, poll);

    assert!(matches!(
        outcome,
        super::super::mode_dial::RetuneOutcome::Retuned { to_hz: FT8_20M, .. }
    ));
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
    assert_eq!(tui_readbacks(station.tui_messages()), [old_sample, FT8_20M]);
}

/// PAN-545: the poll checks its epoch only once it holds delivery, so a
/// confirmation in progress fences the older sample out instead of being
/// followed by it.
#[tokio::test]
async fn poll_checks_its_sample_after_a_confirmation_in_progress() {
    let station = Station::new(Ft8).await;
    let display_feed_enabled = std::sync::atomic::AtomicBool::new(false);
    station.op_freq.store(FT4_20M, Ordering::Release);
    let old_epoch = station.bus.mode_dial.dial_epoch();
    let mut last_seen_freq = FT4_20M;
    // The retune's side: delivery held around its confirmed publication.
    let confirming = station.bus.mode_dial.dial_delivery().await;

    let poll = publish_polled_frequency(
        &station.bus,
        &display_feed_enabled,
        old_epoch,
        &station.op_freq,
        FT4_20M,
        true,
        &station.mode,
        &station.last_freq_command,
        &mut last_seen_freq,
    );
    let confirm = async {
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert!(
            station.tui_messages().is_empty(),
            "the older sample was sent during the confirmation"
        );
        station.bus.mode_dial.publish_confirmed_dial(|| {
            publish_retuned_dial(
                &station.last_freq_command,
                Instant::now(),
                &station.bus.mode_dial,
                &station.op_freq,
                [FT4_20M, FT4_20M],
                FT8_20M,
            )
        });
        drop(confirming);
    };
    tokio::join!(poll, confirm);

    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
    assert!(
        station.tui_messages().is_empty(),
        "the older sample reached the TUI after the confirmation"
    );
}

#[tokio::test]
async fn ft4_to_ft8_retunes_the_confirmed_receive_dial() {
    let station = Station::new(Ft4).await;
    let rig = rig_at(FT4_20M).await;
    let request = station.switch(Ft4, Ft8);
    let outcome = station.retune(&rig, request).await;
    assert_eq!(
        outcome,
        super::super::mode_dial::RetuneOutcome::Retuned {
            from_hz: FT4_20M,
            to_hz: FT8_20M
        }
    );
    assert_eq!(dial(&rig).await, FT8_20M);
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
    assert_eq!(station.in_flight.load(Ordering::Acquire), 0);
    assert!(station.gate.try_lock().is_ok(), "the PTT gate is released");
    report_retune_outcome(&station.bus, request, outcome).await;
    let msgs = station.tui_messages();
    assert!(matches!(
        msgs.as_slice(),
        [
            crate::message_bus::RigControlMessage::FrequencyResponse {
                frequency: FT8_20M,
                ..
            },
            crate::message_bus::RigControlMessage::ModeDialNotice {
                mode: Ft8,
                generation: 1,
                retuned: Some((FT4_20M, FT8_20M)),
                warning: None,
            }
        ]
    ));
}

#[tokio::test]
async fn ft8_to_ft4_uses_the_same_band_rule() {
    let station = Station::new(Ft8).await;
    let rig = rig_at(FT8_20M).await;
    let request = station.switch(Ft8, Ft4);
    assert!(matches!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Retuned { to_hz: FT4_20M, .. }
    ));
    assert_eq!(dial(&rig).await, FT4_20M);
}

#[tokio::test]
async fn mode_switch_preserves_a_hand_tuned_dial() {
    let station = Station::new(Ft4).await;
    let rig = rig_at(14_085_000).await;
    let request = station.switch(Ft4, Ft8);
    let outcome = station.retune(&rig, request).await;
    assert_eq!(
        outcome,
        super::super::mode_dial::RetuneOutcome::NotStandard {
            dial_hz: 14_085_000
        }
    );
    assert_eq!(dial(&rig).await, 14_085_000);
    assert_eq!(
        station.op_freq.load(Ordering::Acquire),
        0,
        "nothing published"
    );
    report_retune_outcome(&station.bus, request, outcome).await;
    // Validate AC4/F3: the fresh read is shown as the confirmed dial, with no
    // retune and no warning, so a stale title follows the rig.
    let msgs = station.tui_messages();
    assert!(
        matches!(
            msgs.as_slice(),
            [crate::message_bus::RigControlMessage::ModeDialNotice {
                mode: Ft8,
                generation: 1,
                retuned: Some((14_085_000, 14_085_000)),
                warning: None,
            }]
        ),
        "{msgs:?}"
    );
}

/// Validate F2: a band key, Shift+F or spot QSY commanded after the switch
/// supersedes the retune, which writes nothing.
#[tokio::test]
async fn newer_operator_qsy_supersedes_the_retune() {
    let station = Station::new(Ft4).await;
    let rig = rig_at(FT4_20M).await;
    let request = station.switch(Ft4, Ft8);
    *station.last_freq_command.lock().unwrap() = Some((18_100_000, Instant::now()));
    assert_eq!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Stale
    );
    assert_eq!(dial(&rig).await, FT4_20M, "no obsolete write");

    // A dial command from before the switch does not supersede it.
    let _back = station.switch(Ft8, Ft4);
    let request = station.switch(Ft4, Ft8);
    assert!(matches!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Retuned { to_hz: FT8_20M, .. }
    ));
}

/// PAN-552: a confirmation a newer QSY refuses still advances the dial epoch,
/// so a poll that took its epoch during readback cannot publish the outgoing
/// dial over the QSY.
#[tokio::test(start_paused = true)]
async fn operator_qsy_during_readback_supersedes_confirmed_dial_publication() {
    let station = Station::new(Ft4).await;
    let rig = rig_at(FT4_20M).await;
    let request = station.switch(Ft4, Ft8);
    let original_epoch = station.bus.mode_dial.dial_epoch();
    let qsy_hz = 7_074_000;

    let (outcome, poll_epoch) = tokio::join!(
        biased;
        station.retune(&rig, request),
        async {
            // The retune holds the gate until its write is acknowledged.
            // MockRig's next read suspends, so the QSY lands during readback.
            let _gate = station.gate.lock().await;
            // A Hamlib poll starting now passes the pre-write fence and may
            // still read the outgoing FT4 dial.
            let poll_epoch = station.bus.mode_dial.dial_epoch();
            assert_eq!(poll_epoch, original_epoch + 1);
            let mut command = station.last_freq_command.lock().unwrap();
            station.op_freq.store(qsy_hz, Ordering::Release);
            let requested_at = *station.requested_at.lock().unwrap();
            *command = Some((qsy_hz, requested_at + Duration::from_millis(1)));
            poll_epoch
        }
    );

    // The newer QSY owns the dial, so the retune reports nothing.
    assert_eq!(outcome, super::super::mode_dial::RetuneOutcome::Stale);
    assert_eq!(station.op_freq.load(Ordering::Acquire), qsy_hz);

    // The refused confirmation still moved the epoch, so that poll's
    // outgoing sample cannot overwrite the QSY.
    station
        .bus
        .mode_dial
        .publish_poll_dial(poll_epoch, FT4_20M, &station.op_freq, || {});
    assert_eq!(
        station.op_freq.load(Ordering::Acquire),
        qsy_hz,
        "a poll from before the refused confirmation published its dial"
    );

    // A poll that starts after the refusal publishes normally.
    let fresh_hz = 7_075_000;
    let fresh_epoch = station.bus.mode_dial.dial_epoch();
    station
        .bus
        .mode_dial
        .publish_poll_dial(fresh_epoch, fresh_hz, &station.op_freq, || {});
    assert_eq!(station.op_freq.load(Ordering::Acquire), fresh_hz);
}

/// Validate F4: a write the rig acknowledges without moving publishes no dial,
/// and a retune fences out polls that read the old dial.
#[tokio::test(start_paused = true)]
async fn unconfirmed_retune_publishes_no_dial() {
    let station = Station::new(Ft4).await;
    station.op_freq.store(FT4_20M, Ordering::Release);
    let rig = StuckDialRig(rig_at(FT4_20M).await);
    let request = station.switch(Ft4, Ft8);
    let epoch = station.bus.mode_dial.dial_epoch();
    let outcome = station.retune(&rig, request).await;
    assert_eq!(
        outcome,
        super::super::mode_dial::RetuneOutcome::Unconfirmed { target_hz: FT8_20M }
    );
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT4_20M);
    assert_ne!(
        station.bus.mode_dial.dial_epoch(),
        epoch,
        "polls are fenced"
    );
    drop(rig);
}

/// How long the poll-first half gives the retune to commit while the poll sits
/// between its epoch check and its store. A pass never depends on it: with the
/// publication serialized, the retune cannot finish inside that window, so
/// the wait always runs out. It only bounds how long an unserialized build,
/// whose retune needs about 30 ms of `MockRig` I/O, has to commit there.
const ADMITTED_POLL_WINDOW: Duration = Duration::from_secs(1);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_poll_cannot_overwrite_confirmed_retune() {
    // The poll is admitted to publish its 14.080 MHz read and is held before
    // its store while the retune runs.
    let station = Arc::new(Station::new(Ft4).await);
    station.op_freq.store(FT4_20M, Ordering::Release);
    let rig = Arc::new(rig_at(FT4_20M).await);
    let old_epoch = station.bus.mode_dial.dial_epoch();
    let request = station.switch(Ft4, Ft8);
    let (admitted_tx, admitted_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    let poll_station = station.clone();
    let poll = std::thread::spawn(move || {
        poll_station.bus.mode_dial.publish_poll_dial(
            old_epoch,
            FT4_20M,
            &poll_station.op_freq,
            || {
                admitted_tx.send(()).unwrap();
                resume_rx.recv().unwrap();
            },
        );
    });
    admitted_rx.recv().unwrap();
    let retune_station = station.clone();
    let retune_rig = rig.clone();
    let mut retune =
        tokio::spawn(async move { retune_station.retune(&*retune_rig, request).await });
    // A retune that committed here would be overwritten by the poll's store.
    let inside_window = tokio::time::timeout(ADMITTED_POLL_WINDOW, &mut retune).await;
    assert!(
        inside_window.is_err(),
        "the retune committed while a poll was admitted: {inside_window:?}"
    );
    resume_tx.send(()).unwrap();
    poll.join().unwrap();
    assert!(matches!(
        retune.await.unwrap(),
        super::super::mode_dial::RetuneOutcome::Retuned { .. }
    ));
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);

    // The poll's read was already in flight when the retune committed.
    let station = Station::new(Ft4).await;
    station.op_freq.store(FT4_20M, Ordering::Release);
    let old_epoch = station.bus.mode_dial.dial_epoch();
    let request = station.switch(Ft4, Ft8);
    let rig = rig_at(FT4_20M).await;
    assert!(matches!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Retuned { .. }
    ));
    station
        .bus
        .mode_dial
        .publish_poll_dial(old_epoch, FT4_20M, &station.op_freq, || {});
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
}

#[tokio::test]
async fn fresh_poll_can_publish_after_confirmed_retune() {
    let station = Station::new(Ft4).await;
    let rig = rig_at(FT4_20M).await;
    let request = station.switch(Ft4, Ft8);
    assert!(matches!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Retuned { .. }
    ));
    rig.set_frequency(pancetta_hamlib::Vfo::Current, 14_085_000)
        .await
        .unwrap();
    let epoch = station.bus.mode_dial.dial_epoch();
    let sample = dial(&rig).await;
    station
        .bus
        .mode_dial
        .publish_poll_dial(epoch, sample, &station.op_freq, || {});
    assert_eq!(station.op_freq.load(Ordering::Acquire), 14_085_000);
}

#[tokio::test]
async fn keyed_stale_or_busy_retunes_leave_the_cat_dial_alone() {
    let station = Station::new(Ft4).await;
    let rig = rig_at(FT4_20M).await;

    // Keyed by the TX worker.
    let request = station.switch(Ft4, Ft8);
    station.ptt_active.store(true, Ordering::Release);
    let outcome = station.retune(&rig, request).await;
    assert_eq!(outcome, super::super::mode_dial::RetuneOutcome::Keyed);
    station.ptt_active.store(false, Ordering::Release);
    report_retune_outcome(&station.bus, request, outcome).await;
    assert!(station.tui_messages().iter().any(|m| matches!(
        m,
        crate::message_bus::RigControlMessage::ModeDialNotice { warning: Some(w), retuned: None, .. }
            if w == "Rig is transmitting. Check the dial for FT8."
    )));

    // Keyed by manual PTT the Hamlib tracker holds.
    *station.ptt_on_since.write().await = Some(KeyedSince::at(pancetta_agent::arm::ArmTime::now()));
    assert_eq!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Keyed
    );
    *station.ptt_on_since.write().await = None;

    // An active QSO.
    station.qsos.write().unwrap().insert("K1ABC".into());
    assert_eq!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Blocked
    );
    station.qsos.write().unwrap().clear();

    // Split is on: TX would stay on the old dial.
    station.split_tx_hz.store(14_081_500, Ordering::Release);
    assert_eq!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Blocked
    );
    station.split_tx_hz.store(0, Ordering::Release);

    // An operator SetFrequency is still waiting for its retry.
    station.pending.lock().unwrap().insert(
        pancetta_hamlib::Vfo::Current,
        ComponentMessage::new(
            ComponentId::Tui,
            ComponentId::Hamlib,
            MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                vfo: 0,
                frequency: FT4_20M,
            }),
            Instant::now(),
        ),
    );
    assert_eq!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Blocked
    );
    station.pending.lock().unwrap().clear();

    // A newer mode switch superseded the request.
    let _newer = station.switch(Ft8, Ft4);
    assert_eq!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Stale
    );

    // The PTT gate stays held (a key-down in progress).
    let request = station.switch(Ft4, Ft8);
    let held = station.gate.lock().await;
    assert_eq!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Keyed
    );
    drop(held);
    assert_eq!(dial(&rig).await, FT4_20M, "no ineligible request writes");
}

#[tokio::test]
async fn startup_warns_about_the_other_mode_without_retuning() {
    let station = Station::new(Ft8).await;
    report_startup_dial(&station.bus, true, FT4_20M, &station.mode).await;
    let msgs = station.tui_messages();
    assert!(
        matches!(
            msgs.as_slice(),
            [
                crate::message_bus::RigControlMessage::FrequencyResponse {
                    frequency: FT4_20M,
                    ..
                },
                crate::message_bus::RigControlMessage::ModeDialNotice {
                    mode: Ft8,
                    retuned: None,
                    warning: Some(w),
                    ..
                }
            ] if w == "FT4 dial 14.080 MHz. FT8 uses 14.074 MHz on 20m."
        ),
        "{msgs:?}"
    );
    // Later reads never warn again.
    report_startup_dial(&station.bus, true, FT4_20M, &station.mode).await;
    assert!(station.tui_messages().is_empty());
}

#[tokio::test]
async fn startup_skips_mock_dials_and_warns_after_a_failed_first_read() {
    let station = Station::new(Ft8).await;
    // Mock or replay frequency data is never checked, and does not use up the check.
    report_startup_dial(&station.bus, false, FT4_20M, &station.mode).await;
    assert!(station.tui_messages().is_empty());
    // A zero first read (failed or unknown) leaves the check for the next.
    report_startup_dial(&station.bus, true, 0, &station.mode).await;
    assert!(station.tui_messages().is_empty());
    report_startup_dial(&station.bus, true, FT4_20M, &station.mode).await;
    assert_eq!(station.tui_messages().len(), 2, "dial, then the warning");

    // A matching dial is silent.
    let station = Station::new(Ft8).await;
    report_startup_dial(&station.bus, true, FT8_20M, &station.mode).await;
    assert!(station.tui_messages().is_empty());
}

#[tokio::test]
async fn failed_cat_write_keeps_the_mode_and_reports_failure() {
    let station = Station::new(Ft4).await;
    let request = station.switch(Ft4, Ft8);
    for outcome in [
        super::super::mode_dial::RetuneOutcome::ReadFailed,
        super::super::mode_dial::RetuneOutcome::WriteFailed { target_hz: FT8_20M },
        super::super::mode_dial::RetuneOutcome::Unconfirmed { target_hz: FT8_20M },
    ] {
        report_retune_outcome(&station.bus, request, outcome).await;
        let msgs = station.tui_messages();
        // No optimistic dial: only the warning, and the mode stays switched.
        assert!(
            matches!(
                msgs.as_slice(),
                [crate::message_bus::RigControlMessage::ModeDialNotice {
                    mode: Ft8,
                    retuned: None,
                    warning: Some(w),
                    ..
                }] if w == "Could not retune the rig for FT8. Check the dial."
            ),
            "{outcome:?}: {msgs:?}"
        );
        assert_eq!(station.mode.load(Ordering::Acquire), Ft8.as_u8());
    }
}

/// Acknowledges every frequency write without moving the dial.
struct StuckDialRig(pancetta_hamlib::MockRig);

#[async_trait::async_trait]
impl RigControl for StuckDialRig {
    async fn connect(&self) -> anyhow::Result<()> {
        self.0.connect().await
    }
    async fn disconnect(&self) -> anyhow::Result<()> {
        self.0.disconnect().await
    }
    async fn get_status(&self) -> anyhow::Result<pancetta_hamlib::RigStatus> {
        self.0.get_status().await
    }
    async fn set_frequency(&self, _vfo: pancetta_hamlib::Vfo, _freq: u64) -> anyhow::Result<()> {
        Ok(())
    }
    async fn get_frequency(&self, vfo: pancetta_hamlib::Vfo) -> anyhow::Result<u64> {
        self.0.get_frequency(vfo).await
    }
    async fn set_mode(
        &self,
        vfo: pancetta_hamlib::Vfo,
        mode: pancetta_hamlib::Mode,
        width: Option<i32>,
    ) -> anyhow::Result<()> {
        self.0.set_mode(vfo, mode, width).await
    }
    async fn get_mode(
        &self,
        vfo: pancetta_hamlib::Vfo,
    ) -> anyhow::Result<(pancetta_hamlib::Mode, i32)> {
        self.0.get_mode(vfo).await
    }
    async fn set_vfo(&self, vfo: pancetta_hamlib::Vfo) -> anyhow::Result<()> {
        self.0.set_vfo(vfo).await
    }
    async fn get_vfo(&self) -> anyhow::Result<pancetta_hamlib::Vfo> {
        self.0.get_vfo().await
    }
    async fn set_ptt(
        &self,
        vfo: pancetta_hamlib::Vfo,
        ptt: pancetta_hamlib::PttState,
    ) -> anyhow::Result<()> {
        self.0.set_ptt(vfo, ptt).await
    }
    async fn get_ptt(
        &self,
        vfo: pancetta_hamlib::Vfo,
    ) -> anyhow::Result<pancetta_hamlib::PttState> {
        self.0.get_ptt(vfo).await
    }
    async fn set_power_level(&self, level: f32) -> anyhow::Result<()> {
        self.0.set_power_level(level).await
    }
    async fn get_power_level(&self) -> anyhow::Result<f32> {
        self.0.get_power_level().await
    }
    async fn get_s_meter(&self) -> anyhow::Result<i32> {
        self.0.get_s_meter().await
    }
    async fn get_swr(&self) -> anyhow::Result<f32> {
        self.0.get_swr().await
    }
    async fn set_memory_channel(
        &self,
        vfo: pancetta_hamlib::Vfo,
        channel: i32,
    ) -> anyhow::Result<()> {
        self.0.set_memory_channel(vfo, channel).await
    }
    async fn get_memory_channel(&self, vfo: pancetta_hamlib::Vfo) -> anyhow::Result<i32> {
        self.0.get_memory_channel(vfo).await
    }
    async fn set_scan(&self, vfo: pancetta_hamlib::Vfo, enable: bool) -> anyhow::Result<()> {
        self.0.set_scan(vfo, enable).await
    }
    async fn get_info(&self) -> anyhow::Result<String> {
        self.0.get_info().await
    }
}

/// Codex review on PR 839: a band key or Shift+F that lands while the retune
/// awaits its readback keeps its dial. Both a writer that has stamped its
/// command and one that has stored its dial but not yet stamped it (the
/// band-hop order) win over the late confirmation, which then reports
/// nothing.
#[tokio::test]
async fn operator_qsy_during_the_readback_keeps_its_dial() {
    const OPERATOR_HZ: u64 = 18_100_000;
    for stamp in [true, false] {
        let station = Station::new(Ft4).await;
        station.op_freq.store(FT4_20M, Ordering::Release);
        let rig = QsyDuringReadbackRig {
            rig: rig_at(FT4_20M).await,
            station: &station,
            dial_hz: OPERATOR_HZ,
            stamp,
        };
        let request = station.switch(Ft4, Ft8);
        let outcome = station.retune(&rig, request).await;
        assert_eq!(
            outcome,
            super::super::mode_dial::RetuneOutcome::Stale,
            "stamped={stamp}"
        );
        assert_eq!(
            station.op_freq.load(Ordering::Acquire),
            OPERATOR_HZ,
            "stamped={stamp}: the newer operator dial stays published"
        );
        report_retune_outcome(&station.bus, request, outcome).await;
        assert!(station.tui_messages().is_empty(), "stamped={stamp}");
    }

    // Without a newer command, the confirmed dial is still published, also
    // over a poll that stored the pre-write rig dial during the readback.
    let station = Station::new(Ft4).await;
    let rig = QsyDuringReadbackRig {
        rig: rig_at(FT4_20M).await,
        station: &station,
        dial_hz: FT4_20M,
        stamp: false,
    };
    let request = station.switch(Ft4, Ft8);
    assert!(matches!(
        station.retune(&rig, request).await,
        super::super::mode_dial::RetuneOutcome::Retuned { to_hz: FT8_20M, .. }
    ));
    assert_eq!(station.op_freq.load(Ordering::Acquire), FT8_20M);
}

/// Moves the dial like `MockRig`, then stores (and optionally stamps) an
/// operator QSY the way `qsy_send` would, before the readback runs.
struct QsyDuringReadbackRig<'a> {
    rig: pancetta_hamlib::MockRig,
    station: &'a Station,
    dial_hz: u64,
    stamp: bool,
}

#[async_trait::async_trait]
impl RigControl for QsyDuringReadbackRig<'_> {
    async fn connect(&self) -> anyhow::Result<()> {
        self.rig.connect().await
    }
    async fn disconnect(&self) -> anyhow::Result<()> {
        self.rig.disconnect().await
    }
    async fn get_status(&self) -> anyhow::Result<pancetta_hamlib::RigStatus> {
        self.rig.get_status().await
    }
    async fn set_frequency(&self, vfo: pancetta_hamlib::Vfo, freq: u64) -> anyhow::Result<()> {
        self.rig.set_frequency(vfo, freq).await?;
        self.station.op_freq.store(self.dial_hz, Ordering::Release);
        if self.stamp {
            *self.station.last_freq_command.lock().unwrap() = Some((self.dial_hz, Instant::now()));
        }
        Ok(())
    }
    async fn get_frequency(&self, vfo: pancetta_hamlib::Vfo) -> anyhow::Result<u64> {
        self.rig.get_frequency(vfo).await
    }
    async fn set_mode(
        &self,
        vfo: pancetta_hamlib::Vfo,
        mode: pancetta_hamlib::Mode,
        width: Option<i32>,
    ) -> anyhow::Result<()> {
        self.rig.set_mode(vfo, mode, width).await
    }
    async fn get_mode(
        &self,
        vfo: pancetta_hamlib::Vfo,
    ) -> anyhow::Result<(pancetta_hamlib::Mode, i32)> {
        self.rig.get_mode(vfo).await
    }
    async fn set_vfo(&self, vfo: pancetta_hamlib::Vfo) -> anyhow::Result<()> {
        self.rig.set_vfo(vfo).await
    }
    async fn get_vfo(&self) -> anyhow::Result<pancetta_hamlib::Vfo> {
        self.rig.get_vfo().await
    }
    async fn set_ptt(
        &self,
        vfo: pancetta_hamlib::Vfo,
        ptt: pancetta_hamlib::PttState,
    ) -> anyhow::Result<()> {
        self.rig.set_ptt(vfo, ptt).await
    }
    async fn get_ptt(
        &self,
        vfo: pancetta_hamlib::Vfo,
    ) -> anyhow::Result<pancetta_hamlib::PttState> {
        self.rig.get_ptt(vfo).await
    }
    async fn set_power_level(&self, level: f32) -> anyhow::Result<()> {
        self.rig.set_power_level(level).await
    }
    async fn get_power_level(&self) -> anyhow::Result<f32> {
        self.rig.get_power_level().await
    }
    async fn get_s_meter(&self) -> anyhow::Result<i32> {
        self.rig.get_s_meter().await
    }
    async fn get_swr(&self) -> anyhow::Result<f32> {
        self.rig.get_swr().await
    }
    async fn set_memory_channel(
        &self,
        vfo: pancetta_hamlib::Vfo,
        channel: i32,
    ) -> anyhow::Result<()> {
        self.rig.set_memory_channel(vfo, channel).await
    }
    async fn get_memory_channel(&self, vfo: pancetta_hamlib::Vfo) -> anyhow::Result<i32> {
        self.rig.get_memory_channel(vfo).await
    }
    async fn set_scan(&self, vfo: pancetta_hamlib::Vfo, enable: bool) -> anyhow::Result<()> {
        self.rig.set_scan(vfo, enable).await
    }
    async fn get_info(&self) -> anyhow::Result<String> {
        self.rig.get_info().await
    }
}

use crate::coordinator::band_hop::{execute_band_hop, BandHopCtx, BandHopOutcome};
use crate::coordinator::spot_call::{qsy_send, QsyCtx};

struct World {
    bus: MessageBus,
    gate: Arc<tokio::sync::Mutex<()>>,
    mode: std::sync::atomic::AtomicU8,
    ptt_active: Arc<std::sync::atomic::AtomicBool>,
    ptt_on_since: tokio::sync::RwLock<Option<KeyedSince>>,
    shutdown: std::sync::atomic::AtomicBool,
    qsos: std::sync::RwLock<std::collections::HashSet<String>>,
    in_flight: Arc<std::sync::atomic::AtomicU32>,
    epoch: std::sync::atomic::AtomicU64,
    split_tx_hz: Arc<std::sync::atomic::AtomicU64>,
    pending: std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
    op_freq: Arc<std::sync::atomic::AtomicU64>,
    last_freq_command: Arc<std::sync::Mutex<Option<(u64, Instant)>>>,
    requested_at: Instant,
    // keep receivers alive so the channels are "full", not "closed"
    _rx: Vec<crossbeam_channel::Receiver<ComponentMessage>>,
}

async fn world(saturate_hamlib: bool) -> World {
    let bus = MessageBus::new(16).unwrap();
    let mut rx = Vec::new();
    for id in [ComponentId::Tui, ComponentId::Qso, ComponentId::Hamlib] {
        rx.push(bus.create_channel(id).await.unwrap().1);
    }
    if saturate_hamlib {
        let mut filled = 0;
        loop {
            let msg = ComponentMessage::new(
                ComponentId::Autonomous,
                ComponentId::Hamlib,
                MessageType::RigControl(crate::message_bus::RigControlMessage::SetFrequency {
                    vfo: 0,
                    frequency: FT4_20M,
                }),
                Instant::now(),
            );
            if !bus.send_message_checked(msg).await.unwrap() {
                break;
            }
            filled += 1;
            assert!(filled < 100_000);
        }
    }
    World {
        bus,
        gate: Arc::new(tokio::sync::Mutex::new(())),
        mode: std::sync::atomic::AtomicU8::new(Ft4.as_u8()),
        ptt_active: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        ptt_on_since: tokio::sync::RwLock::new(None),
        shutdown: std::sync::atomic::AtomicBool::new(false),
        qsos: std::sync::RwLock::new(Default::default()),
        in_flight: Arc::new(std::sync::atomic::AtomicU32::new(0)),
        epoch: std::sync::atomic::AtomicU64::new(0),
        split_tx_hz: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        pending: std::sync::Mutex::new(HashMap::new()),
        op_freq: Arc::new(std::sync::atomic::AtomicU64::new(FT4_20M)),
        last_freq_command: Arc::new(std::sync::Mutex::new(None)),
        requested_at: Instant::now(),
        _rx: rx,
    }
}

impl World {
    async fn retune(
        &self,
        rig: &dyn RigControl,
        request: super::super::mode_dial::RetuneRequest,
    ) -> super::super::mode_dial::RetuneOutcome {
        let outcome = retune_for_mode(
            rig,
            request,
            self.requested_at,
            &self.bus,
            &self.gate,
            &self.mode,
            &self.ptt_active,
            &self.ptt_on_since,
            &self.shutdown,
            &self.qsos,
            &self.in_flight,
            &self.epoch,
            &self.split_tx_hz,
            &self.pending,
            &self.last_freq_command,
            &self.op_freq,
        )
        .await;
        // The speculative QSY stamp is still present when CAT confirms.
        assert_eq!(
            self.last_freq_command
                .lock()
                .unwrap()
                .as_ref()
                .map(|(hz, _)| *hz),
            Some(18_100_000)
        );
        outcome
    }
    fn request(&self) -> super::super::mode_dial::RetuneRequest {
        self.mode.store(Ft8.as_u8(), Ordering::Release);
        super::super::mode_dial::RetuneRequest {
            from: Ft4,
            to: Ft8,
            generation: self.bus.mode_dial.advance(),
        }
    }
    fn qsy_ctx(&self) -> QsyCtx {
        let (tui_msg_tx, _r) = crossbeam_channel::unbounded();
        let (_w, operator_watch) = tokio::sync::watch::channel(None);
        QsyCtx {
            bus: self.bus.clone(),
            operating_freq_hz: self.op_freq.clone(),
            last_freq_command: self.last_freq_command.clone(),
            split_tx_hz: self.split_tx_hz.clone(),
            tui_msg_tx,
            operator_watch,
        }
    }
    fn hop_ctx(&self) -> BandHopCtx {
        BandHopCtx {
            bus: self.bus.clone(),
            operating_frequency_hz: self.op_freq.clone(),
            last_freq_command: self.last_freq_command.clone(),
            split_tx_hz: self.split_tx_hz.clone(),
            display_feed_enabled: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            ptt_active: self.ptt_active.clone(),
            ptt_sync_gate: self.gate.clone(),
            qso_transition_gate: Arc::new(tokio::sync::Mutex::new(())),
            active_is_ft4: false,
            fox_mode: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }
}

fn reason() -> pancetta_qso::BandHopReason {
    pancetta_qso::BandHopReason::NeededActivity {
        from: Some(pancetta_core::Band::Band20m),
        to: pancetta_core::Band::Band17m,
        to_needed: 2,
        to_atno: 0,
        from_needed: 0,
        idle_mins: 10,
        grey_line: None,
    }
}

/// Operator/spot QSY via `qsy_send`, refused while the retune reads back.
#[tokio::test(start_paused = true)]
async fn pan553_refused_qsy_restores_confirmed_dial() {
    let w = world(true).await;
    let rig = rig_at(FT4_20M).await;
    let request = w.request();
    let ctx = w.qsy_ctx();
    let (_outcome, delivered) = tokio::join!(
        biased;
        w.retune(&rig, request),
        async {
            // Free once the retune's write is acknowledged (readback pending).
            drop(w.gate.lock().await);
            // Split on: the band change clears it through a ~75 ms retry,
            // which parks this QSY between its stamp and its rollback.
            w.split_tx_hz.store(14_081_500, Ordering::Release);
            qsy_send(&ctx, ComponentId::Tui, 0, 18_100_000).await
        }
    );
    assert_eq!(delivered, None, "the QSY was refused");
    assert!(w.last_freq_command.lock().unwrap().is_none());
    assert_eq!(
        dial(&rig).await,
        FT8_20M,
        "the rig sits on the retuned dial"
    );
    assert_eq!(
        w.op_freq.load(Ordering::Acquire),
        FT8_20M,
        "shared dial must follow the rig"
    );
}

/// Autonomous band hop, refused while the retune reads back.
#[tokio::test(start_paused = true)]
async fn pan553_refused_band_hop_restores_confirmed_dial() {
    let w = world(true).await;
    let rig = rig_at(FT4_20M).await;
    let request = w.request();
    let ctx = w.hop_ctx();
    let (_outcome, hop) = tokio::join!(
        biased;
        w.retune(&rig, request),
        async {
            drop(w.gate.lock().await);
            w.split_tx_hz.store(14_081_500, Ordering::Release);
            execute_band_hop(&ctx, 18_100_000, &reason(), None).await
        }
    );
    assert!(matches!(hop, BandHopOutcome::Waiting(_)), "{hop:?}");
    assert!(w.last_freq_command.lock().unwrap().is_none());
    assert_eq!(dial(&rig).await, FT8_20M);
    assert_eq!(w.op_freq.load(Ordering::Acquire), FT8_20M);
}

/// Control: the same overlap with room in the Hamlib channel. The QSY is
/// delivered, nothing rolls back, and the QSY dial stands.
#[tokio::test(start_paused = true)]
async fn pan553_delivered_qsy_keeps_its_dial() {
    let w = world(false).await;
    let rig = rig_at(FT4_20M).await;
    let request = w.request();
    let ctx = w.qsy_ctx();
    let (_outcome, delivered) = tokio::join!(
        biased;
        w.retune(&rig, request),
        async {
            drop(w.gate.lock().await);
            qsy_send(&ctx, ComponentId::Tui, 0, 18_100_000).await
        }
    );
    assert!(delivered.is_some());
    assert_eq!(
        w.last_freq_command
            .lock()
            .unwrap()
            .as_ref()
            .map(|(hz, _)| *hz),
        Some(18_100_000)
    );
    assert_eq!(w.op_freq.load(Ordering::Acquire), 18_100_000);
}
