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
    ptt_on_since: tokio::sync::RwLock<Option<Instant>>,
    shutdown: std::sync::atomic::AtomicBool,
    qsos: std::sync::RwLock<std::collections::HashSet<String>>,
    in_flight: Arc<std::sync::atomic::AtomicU32>,
    epoch: std::sync::atomic::AtomicU64,
    split_tx_hz: std::sync::atomic::AtomicU64,
    pending: std::sync::Mutex<HashMap<pancetta_hamlib::Vfo, ComponentMessage>>,
    op_freq: std::sync::atomic::AtomicU64,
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
        }
    }

    /// Commit a switch to `to` the way the relay does and return its request.
    fn switch(
        &self,
        from: pancetta_config::OperatingMode,
        to: pancetta_config::OperatingMode,
    ) -> super::super::mode_dial::RetuneRequest {
        self.mode.store(to.as_u8(), Ordering::Release);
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
        retune_for_mode(
            rig,
            request,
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
    report_retune_outcome(&station.bus, request, outcome).await;
    assert!(station.tui_messages().is_empty(), "nothing to show or warn");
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
    *station.ptt_on_since.write().await = Some(Instant::now());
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
