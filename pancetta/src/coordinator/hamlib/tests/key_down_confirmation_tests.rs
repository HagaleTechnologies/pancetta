// PAN-643: the Hamlib command loop confirms a key-down's `TxDriveAttempt`
// only when the rig answers `set_ptt(On)` with `Ok`. Every discard arm and a
// CAT error leave it unconfirmed, and the TX worker then settles the played
// frame as not sent. End to end through the real `start_hamlib_component`
// command loop on an injected rig.
use super::*;
use crate::coordinator::tx_meter::TxDriveAttempt;
use crate::message_bus::{ComponentMessage, QsoMessage, RigControlMessage, TxOrigin};
use crossbeam_channel::Receiver;
use pancetta_config::Config;
use pancetta_hamlib::{MockRig, MockRigConfig, PttState, RigControl, Vfo};
use pancetta_qso::TxAttemptId;
use std::sync::atomic::AtomicBool;

const Q1_TEXT: &str = "K1ABC W9XYZ FN20";

fn mock_rig() -> Arc<MockRig> {
    Arc::new(MockRig::new(MockRigConfig {
        connection_delay_ms: 0,
        operation_delay_ms: 0,
        ..Default::default()
    }))
}

/// Delegates to `MockRig`, but answers every `set_ptt(On)` with a CAT
/// error. The rig stays connected, so polling stays healthy and the TX hard
/// mute (I18) does not trip.
struct RejectingKeyDownRig {
    inner: Arc<MockRig>,
}

#[async_trait::async_trait]
impl RigControl for RejectingKeyDownRig {
    async fn connect(&self) -> anyhow::Result<()> {
        self.inner.connect().await
    }
    async fn disconnect(&self) -> anyhow::Result<()> {
        self.inner.disconnect().await
    }
    async fn get_status(&self) -> anyhow::Result<pancetta_hamlib::RigStatus> {
        self.inner.get_status().await
    }
    async fn set_frequency(&self, vfo: Vfo, freq: u64) -> anyhow::Result<()> {
        self.inner.set_frequency(vfo, freq).await
    }
    async fn get_frequency(&self, vfo: Vfo) -> anyhow::Result<u64> {
        self.inner.get_frequency(vfo).await
    }
    async fn set_mode(
        &self,
        vfo: Vfo,
        mode: pancetta_hamlib::Mode,
        width: Option<i32>,
    ) -> anyhow::Result<()> {
        self.inner.set_mode(vfo, mode, width).await
    }
    async fn get_mode(&self, vfo: Vfo) -> anyhow::Result<(pancetta_hamlib::Mode, i32)> {
        self.inner.get_mode(vfo).await
    }
    async fn set_vfo(&self, vfo: Vfo) -> anyhow::Result<()> {
        self.inner.set_vfo(vfo).await
    }
    async fn get_vfo(&self) -> anyhow::Result<Vfo> {
        self.inner.get_vfo().await
    }
    async fn set_ptt(&self, vfo: Vfo, ptt: PttState) -> anyhow::Result<()> {
        if ptt == PttState::On {
            return Err(anyhow::anyhow!("RPRT -9"));
        }
        self.inner.set_ptt(vfo, ptt).await
    }
    async fn get_ptt(&self, vfo: Vfo) -> anyhow::Result<PttState> {
        self.inner.get_ptt(vfo).await
    }
    async fn set_power_level(&self, level: f32) -> anyhow::Result<()> {
        self.inner.set_power_level(level).await
    }
    async fn get_power_level(&self) -> anyhow::Result<f32> {
        self.inner.get_power_level().await
    }
    async fn get_s_meter(&self) -> anyhow::Result<i32> {
        self.inner.get_s_meter().await
    }
    async fn get_swr(&self) -> anyhow::Result<f32> {
        self.inner.get_swr().await
    }
    async fn set_memory_channel(&self, vfo: Vfo, channel: i32) -> anyhow::Result<()> {
        self.inner.set_memory_channel(vfo, channel).await
    }
    async fn get_memory_channel(&self, vfo: Vfo) -> anyhow::Result<i32> {
        self.inner.get_memory_channel(vfo).await
    }
    async fn set_scan(&self, vfo: Vfo, enable: bool) -> anyhow::Result<()> {
        self.inner.set_scan(vfo, enable).await
    }
    async fn get_info(&self) -> anyhow::Result<String> {
        self.inner.get_info().await
    }
}

/// A coordinator whose real Hamlib command loop runs on `rig`, with the
/// PAN-617 mock-rig TX test opt-in set (rig control is off in
/// `Config::default()`).
async fn start_with(
    rig: Arc<dyn RigControl + Send + Sync>,
) -> (
    crate::coordinator::ApplicationCoordinator,
    tempfile::TempDir,
) {
    start_with_optin(rig, true).await
}

/// [`start_with`], choosing whether the PAN-617 mock-rig TX test opt-in is
/// set. Without it the coordinator is a plain rig-off station.
async fn start_with_optin(
    rig: Arc<dyn RigControl + Send + Sync>,
    mock_rig_tx_optin: bool,
) -> (
    crate::coordinator::ApplicationCoordinator,
    tempfile::TempDir,
) {
    let scratch = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    // As in the worker fixtures: Autonomous-sourced requests need the
    // config permission to reach PTT.
    cfg.autonomous.enabled = true;
    let mut coordinator = crate::coordinator::ApplicationCoordinator::new(
        cfg,
        None,
        true, // no_audio
        true, // headless
        None, // no WAV
        None, // no replay
        None, // no test-tx
        1500.0,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        scratch.path().join("config.toml"),
        true,
        Some(scratch.path().to_path_buf()),
    )
    .await
    .expect("coordinator creation should succeed");
    coordinator.pancetta_home_override = Some(scratch.path().to_path_buf());
    coordinator
        .message_bus
        .rig_control_off
        .test_mock_rig_tx
        .store(mock_rig_tx_optin, Ordering::Release);
    coordinator.test_mock_rig = Some(rig);
    coordinator
        .start_hamlib_component()
        .await
        .expect("mock-rig hamlib start should succeed");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !coordinator
        .hamlib_command_loop_ready
        .load(Ordering::Acquire)
    {
        assert!(Instant::now() < deadline, "Hamlib loop must become ready");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (coordinator, scratch)
}

/// Sends one key-down carrying a fresh attempt straight onto Hamlib's
/// route (no producer gates), waits for the loop to handle it, and returns
/// the attempt.
async fn key_down(c: &crate::coordinator::ApplicationCoordinator) -> Arc<TxDriveAttempt> {
    let attempt = TxDriveAttempt::new(false, None);
    let mut msg = ComponentMessage::new(
        ComponentId::Tui,
        ComponentId::Hamlib,
        MessageType::RigControl(RigControlMessage::SetPtt { state: true }),
        Instant::now(),
    );
    msg.tx_drive_attempt = Some(attempt.clone());
    assert_eq!(
        c.message_bus.send_rig_command_if(msg, || true),
        crate::message_bus::SendIfOutcome::Enqueued
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    attempt
}

async fn rig_ptt(rig: &MockRig) -> Option<PttState> {
    rig.get_ptt(Vfo::Current).await.ok()
}

#[tokio::test]
async fn key_down_is_confirmed_when_the_rig_answers_ok() {
    let rig = mock_rig();
    let (c, _scratch) = start_with(rig.clone()).await;
    let attempt = key_down(&c).await;
    assert!(attempt.key_down_confirmed());
    assert_eq!(rig_ptt(&rig).await, Some(PttState::On));
}

#[tokio::test]
async fn cat_error_leaves_the_key_down_unconfirmed() {
    let inner = mock_rig();
    let (c, _scratch) = start_with(Arc::new(RejectingKeyDownRig {
        inner: inner.clone(),
    }))
    .await;
    let attempt = key_down(&c).await;
    assert!(!attempt.key_down_confirmed());
    assert_eq!(rig_ptt(&inner).await, Some(PttState::Off));
}

#[tokio::test]
async fn data_mode_not_ready_leaves_the_key_down_unconfirmed() {
    let rig = mock_rig();
    let (c, _scratch) = start_with(rig.clone()).await;
    c.message_bus.data_mode.configure(true);
    assert!(!c.message_bus.data_mode.is_ready());
    let attempt = key_down(&c).await;
    assert!(!attempt.key_down_confirmed());
    assert_eq!(rig_ptt(&rig).await, Some(PttState::Off));
}

#[tokio::test]
async fn receive_gain_transition_leaves_the_key_down_unconfirmed() {
    let rig = mock_rig();
    let (c, _scratch) = start_with(rig.clone()).await;
    c.message_bus.gain_tx_gate.fetch_or(1, Ordering::AcqRel);
    let attempt = key_down(&c).await;
    assert!(!attempt.key_down_confirmed());
    assert_eq!(rig_ptt(&rig).await, Some(PttState::Off));
}

#[tokio::test]
async fn restart_inhibit_leaves_the_key_down_unconfirmed() {
    let rig = mock_rig();
    let (c, _scratch) = start_with(rig.clone()).await;
    c.tx_restart_inhibit.store(1, Ordering::Release);
    let attempt = key_down(&c).await;
    assert!(!attempt.key_down_confirmed());
    assert_eq!(rig_ptt(&rig).await, Some(PttState::Off));
}

#[tokio::test]
async fn hardware_gate_refusal_leaves_the_key_down_unconfirmed() {
    let rig = mock_rig();
    let (c, _scratch) = start_with(rig.clone()).await;
    assert!(c.message_bus.receive_gain.reserve());
    let attempt = key_down(&c).await;
    assert!(!attempt.key_down_confirmed());
    assert_eq!(rig_ptt(&rig).await, Some(PttState::Off));
}

#[derive(Default)]
struct Seen {
    completions: Vec<(String, bool)>,
    not_sent: Vec<(String, Option<TxAttemptId>)>,
    sent: Vec<String>,
    diagnostics: Vec<(&'static str, String, pancetta_core::DiagnosticLevel)>,
    audio_msgs: usize,
}

struct Receivers {
    autonomous: Receiver<ComponentMessage>,
    qso: Receiver<ComponentMessage>,
    tui: Receiver<ComponentMessage>,
    audio: Receiver<ComponentMessage>,
}

impl Seen {
    fn drain(&mut self, rx: &Receivers) {
        while let Ok(msg) = rx.autonomous.try_recv() {
            if let MessageType::TransmitComplete {
                success,
                message_text,
                ..
            } = msg.message_type
            {
                self.completions.push((message_text, success));
            }
        }
        while let Ok(msg) = rx.qso.try_recv() {
            match msg.message_type {
                MessageType::QsoMessage(QsoMessage::TxFrameNotSent {
                    qso_id, attempt_id, ..
                }) => self.not_sent.push((qso_id, attempt_id)),
                MessageType::QsoMessage(QsoMessage::TxFrameSent { qso_id, .. }) => {
                    self.sent.push(qso_id)
                }
                _ => {}
            }
        }
        while let Ok(msg) = rx.tui.try_recv() {
            if let MessageType::DiagnosticEvent {
                target,
                text,
                level,
                ..
            } = msg.message_type
            {
                self.diagnostics.push((target, text, level));
            }
        }
        while let Ok(msg) = rx.audio.try_recv() {
            if matches!(msg.message_type, MessageType::AudioOutput { .. }) {
                self.audio_msgs += 1;
            }
        }
    }

    fn unconfirmed_diagnostics(
        &self,
    ) -> Vec<&(&'static str, String, pancetta_core::DiagnosticLevel)> {
        self.diagnostics
            .iter()
            .filter(|(_, text, _)| text.contains("rig never confirmed transmit"))
            .collect()
    }
}

/// Starts the real TX worker beside the running Hamlib loop and sends
/// `Q1_TEXT` for TX-live QSO `q1`, attempt 7, as Autonomous. Watches the
/// rig's PTT while it waits for the frame's `TransmitComplete`.
async fn air_q1(
    c: &mut crate::coordinator::ApplicationCoordinator,
    rig: &MockRig,
) -> (Seen, Vec<Option<PttState>>) {
    let bus = c.message_bus.clone();
    let rx = Receivers {
        autonomous: bus
            .get_or_create_channel(ComponentId::Autonomous)
            .await
            .unwrap()
            .1,
        qso: bus.get_or_create_channel(ComponentId::Qso).await.unwrap().1,
        tui: bus.get_or_create_channel(ComponentId::Tui).await.unwrap().1,
        audio: bus
            .get_or_create_channel(ComponentId::Audio)
            .await
            .unwrap()
            .1,
    };
    c.active_tx_qsos
        .write()
        .unwrap()
        .insert(crate::coordinator::active_tx_qso_key("q1"));
    c.start_transmitter_component().await.unwrap();
    c.message_bus
        .send_message(ComponentMessage::new(
            ComponentId::Autonomous,
            ComponentId::Ft8Transmitter,
            MessageType::TransmitRequest {
                attempt_id: Some(TxAttemptId(7)),
                message_text: Q1_TEXT.into(),
                frequency_offset: 1500.0,
                qso_id: Some("q1".into()),
                tx_parity: None,
                origin: TxOrigin::Local,
                remote_client_key_id: None,
            },
            Instant::now(),
        ))
        .await
        .unwrap();
    let mut seen = Seen::default();
    let mut ptt_reads = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline && seen.completions.is_empty() {
        seen.drain(&rx);
        ptt_reads.push(rig_ptt(rig).await);
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    seen.drain(&rx);
    (seen, ptt_reads)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cat_error_on_key_down_settles_the_frame_as_not_sent() {
    let inner = mock_rig();
    let (mut c, _scratch) = start_with(Arc::new(RejectingKeyDownRig {
        inner: inner.clone(),
    }))
    .await;
    assert!(c.message_bus.has_rig_route());
    let (seen, ptt_reads) = air_q1(&mut c, &inner).await;

    assert!(seen.audio_msgs >= 1, "the frame's audio was enqueued");
    assert_eq!(
        seen.completions,
        vec![(Q1_TEXT.to_string(), false)],
        "Autonomous hears one failed completion"
    );
    assert_eq!(
        seen.not_sent,
        vec![("q1".to_string(), Some(TxAttemptId(7)))],
        "the QSO engine gets one TxFrameNotSent for attempt 7"
    );
    assert!(seen.sent.is_empty(), "no TxFrameSent: {:?}", seen.sent);
    let diags = seen.unconfirmed_diagnostics();
    assert_eq!(diags.len(), 1, "one warning: {:?}", seen.diagnostics);
    assert_eq!(diags[0].0, "tx.ptt");
    assert_eq!(
        diags[0].1,
        format!("rig never confirmed transmit: '{Q1_TEXT}' not sent")
    );
    assert_eq!(diags[0].2, pancetta_core::DiagnosticLevel::Warn);
    assert!(
        ptt_reads.iter().all(|p| *p == Some(PttState::Off)),
        "the rig never keyed: {ptt_reads:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn confirmed_key_down_reports_the_frame_as_sent() {
    let rig = mock_rig();
    let (mut c, _scratch) = start_with(rig.clone()).await;
    assert!(c.message_bus.has_rig_route());
    let (seen, ptt_reads) = air_q1(&mut c, &rig).await;

    assert!(seen.audio_msgs >= 1, "the frame's audio was enqueued");
    assert_eq!(seen.completions, vec![(Q1_TEXT.to_string(), true)]);
    assert_eq!(seen.sent, vec!["q1".to_string()]);
    assert!(seen.not_sent.is_empty(), "{:?}", seen.not_sent);
    assert!(
        seen.unconfirmed_diagnostics().is_empty(),
        "{:?}",
        seen.diagnostics
    );
    assert!(
        ptt_reads.contains(&Some(PttState::On)),
        "the mock rig keyed: {ptt_reads:?}"
    );
}

/// PAN-617: a plain rig-off station (`Config::default()`, no
/// `PANCETTA_MOCK_RIG`, no `--test-tx`, no test opt-in) never keys the mock
/// rig and never enqueues the frame's audio, so an audio-keyed (VOX)
/// interface hears nothing. The frame settles as a failed completion.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rig_off_station_never_keys_the_mock_rig() {
    let rig = mock_rig();
    let (mut c, _scratch) = start_with_optin(rig.clone(), false).await;
    assert!(c.message_bus.has_rig_route());
    assert!(
        c.message_bus.rig_control_off.is_muted(),
        "rig control off with no opt-in mutes TX"
    );
    let (seen, ptt_reads) = air_q1(&mut c, &rig).await;

    assert_eq!(seen.audio_msgs, 0, "no transmit audio was enqueued");
    assert_eq!(
        seen.completions,
        vec![(Q1_TEXT.to_string(), false)],
        "the blocked frame reports one failed completion"
    );
    assert!(seen.sent.is_empty(), "no TxFrameSent: {:?}", seen.sent);
    assert!(
        ptt_reads.iter().all(|p| *p == Some(PttState::Off)),
        "the mock rig never keyed: {ptt_reads:?}"
    );
    assert!(
        seen.diagnostics
            .iter()
            .any(|(_, text, _)| text.contains("rig control is off")),
        "the block names its cause: {:?}",
        seen.diagnostics
    );
}

/// PAN-618: delegates to `MockRig` and counts every `set_ptt` call (on and
/// off, from startup to teardown). Polling `get_ptt` can miss a brief
/// key-down; this cannot.
struct PttSpyRig {
    inner: Arc<MockRig>,
    set_ptt_calls: Arc<std::sync::atomic::AtomicUsize>,
    key_downs: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait::async_trait]
impl RigControl for PttSpyRig {
    async fn connect(&self) -> anyhow::Result<()> {
        self.inner.connect().await
    }
    async fn disconnect(&self) -> anyhow::Result<()> {
        self.inner.disconnect().await
    }
    async fn get_status(&self) -> anyhow::Result<pancetta_hamlib::RigStatus> {
        self.inner.get_status().await
    }
    async fn set_frequency(&self, vfo: Vfo, freq: u64) -> anyhow::Result<()> {
        self.inner.set_frequency(vfo, freq).await
    }
    async fn get_frequency(&self, vfo: Vfo) -> anyhow::Result<u64> {
        self.inner.get_frequency(vfo).await
    }
    async fn set_mode(
        &self,
        vfo: Vfo,
        mode: pancetta_hamlib::Mode,
        width: Option<i32>,
    ) -> anyhow::Result<()> {
        self.inner.set_mode(vfo, mode, width).await
    }
    async fn get_mode(&self, vfo: Vfo) -> anyhow::Result<(pancetta_hamlib::Mode, i32)> {
        self.inner.get_mode(vfo).await
    }
    async fn set_vfo(&self, vfo: Vfo) -> anyhow::Result<()> {
        self.inner.set_vfo(vfo).await
    }
    async fn get_vfo(&self) -> anyhow::Result<Vfo> {
        self.inner.get_vfo().await
    }
    async fn set_ptt(&self, vfo: Vfo, ptt: PttState) -> anyhow::Result<()> {
        self.set_ptt_calls.fetch_add(1, Ordering::SeqCst);
        if ptt != PttState::Off {
            self.key_downs.fetch_add(1, Ordering::SeqCst);
        }
        self.inner.set_ptt(vfo, ptt).await
    }
    async fn get_ptt(&self, vfo: Vfo) -> anyhow::Result<PttState> {
        self.inner.get_ptt(vfo).await
    }
    async fn set_power_level(&self, level: f32) -> anyhow::Result<()> {
        self.inner.set_power_level(level).await
    }
    async fn get_power_level(&self) -> anyhow::Result<f32> {
        self.inner.get_power_level().await
    }
    async fn get_s_meter(&self) -> anyhow::Result<i32> {
        self.inner.get_s_meter().await
    }
    async fn get_swr(&self) -> anyhow::Result<f32> {
        self.inner.get_swr().await
    }
    async fn set_memory_channel(&self, vfo: Vfo, channel: i32) -> anyhow::Result<()> {
        self.inner.set_memory_channel(vfo, channel).await
    }
    async fn get_memory_channel(&self, vfo: Vfo) -> anyhow::Result<i32> {
        self.inner.get_memory_channel(vfo).await
    }
    async fn set_scan(&self, vfo: Vfo, enable: bool) -> anyhow::Result<()> {
        self.inner.set_scan(vfo, enable).await
    }
    async fn get_info(&self) -> anyhow::Result<String> {
        self.inner.get_info().await
    }
}

/// PAN-618: a rig-off station with `rig.ptt.method` set, real coordinator
/// construction (which derives the PAN-617 mute from the I15 route), the
/// real Hamlib command loop on a PTT spy around the manual-dial mock rig,
/// and no developer opt-in.
async fn start_rig_off_with_method(
    method: pancetta_config::rig::PttMethod,
) -> (
    crate::coordinator::ApplicationCoordinator,
    tempfile::TempDir,
    Arc<MockRig>,
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    let scratch = tempfile::tempdir().unwrap();
    let mut cfg = Config::default();
    cfg.autonomous.enabled = true;
    cfg.rig.interface.enabled = false;
    cfg.rig.ptt.method = method;
    let mut coordinator = crate::coordinator::ApplicationCoordinator::new(
        cfg,
        None,
        true, // no_audio
        true, // headless
        None, // no WAV
        None, // no replay
        None, // no test-tx
        1500.0,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        scratch.path().join("config.toml"),
        true,
        Some(scratch.path().to_path_buf()),
    )
    .await
    .expect("coordinator creation should succeed");
    coordinator.pancetta_home_override = Some(scratch.path().to_path_buf());
    let inner = mock_rig();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let key_downs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    coordinator.test_mock_rig = Some(Arc::new(PttSpyRig {
        inner: inner.clone(),
        set_ptt_calls: calls.clone(),
        key_downs: key_downs.clone(),
    }));
    coordinator
        .start_hamlib_component()
        .await
        .expect("mock-rig hamlib start should succeed");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !coordinator
        .hamlib_command_loop_ready
        .load(Ordering::Acquire)
    {
        assert!(Instant::now() < deadline, "Hamlib loop must become ready");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    (coordinator, scratch, inner, calls, key_downs)
}

/// Enter the RX dial by hand, through the same `qsy_send` Shift+F uses, and
/// wait for the mock rig to hold it and the command to settle.
async fn qsy_by_hand(c: &crate::coordinator::ApplicationCoordinator, rig: &MockRig, hz: u64) {
    let (tui_msg_tx, _tui_rx) = crossbeam_channel::unbounded();
    let (_operator_tx, operator_watch) = tokio::sync::watch::channel(None);
    let ctx = crate::coordinator::spot_call::QsyCtx {
        bus: c.message_bus.clone(),
        operating_freq_hz: c.operating_frequency_hz.clone(),
        last_freq_command: c.last_freq_command.clone(),
        split_tx_hz: c.split_tx_frequency_hz(),
        tui_msg_tx,
        operator_watch,
    };
    crate::coordinator::spot_call::qsy_send(&ctx, ComponentId::Tui, 0, hz).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.get_frequency(Vfo::Current).await.ok() != Some(hz) {
        assert!(Instant::now() < deadline, "the mock rig must take the dial");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(c.operating_frequency_hz.load(Ordering::Acquire), hz);
}

/// PAN-618 (AC3): with CAT off and 14.074 MHz entered by hand, a due VOX
/// frame enqueues its audio and settles as sent, and no PTT call ever
/// reaches the (mock) rig: the audio-keyed adapter acknowledges it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vox_rig_off_plays_the_frame_without_hardware_ptt() {
    let (mut c, _scratch, rig, calls, _) =
        start_rig_off_with_method(pancetta_config::rig::PttMethod::Vox).await;
    assert!(
        !c.message_bus.rig_control_off.is_muted(),
        "explicit VOX opts the rig-off station into TX"
    );
    qsy_by_hand(&c, &rig, 14_074_000).await;
    let (seen, ptt_reads) = air_q1(&mut c, &rig).await;

    assert!(seen.audio_msgs >= 1, "the frame's audio was enqueued");
    assert_eq!(seen.completions, vec![(Q1_TEXT.to_string(), true)]);
    assert_eq!(seen.sent, vec!["q1".to_string()]);
    assert!(seen.not_sent.is_empty(), "{:?}", seen.not_sent);
    assert!(
        seen.unconfirmed_diagnostics().is_empty(),
        "{:?}",
        seen.diagnostics
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "no set_ptt reached the rig, from startup through the frame"
    );
    assert!(
        ptt_reads.iter().all(|p| *p == Some(PttState::Off)),
        "the mock rig never keyed: {ptt_reads:?}"
    );
}

/// PAN-618 (AC5): the split-aware band-plan gate (I19) uses the dial the
/// operator entered by hand. 14.349 MHz plus the 1500 Hz offset is above the
/// 20 m edge, so the frame is refused before PTT and plays nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn vox_rig_off_band_gate_uses_manual_dial() {
    let (mut c, _scratch, rig, calls, _) =
        start_rig_off_with_method(pancetta_config::rig::PttMethod::Vox).await;
    qsy_by_hand(&c, &rig, 14_349_000).await;
    let (seen, _ptt_reads) = air_q1(&mut c, &rig).await;

    assert_eq!(seen.audio_msgs, 0, "no transmit audio was enqueued");
    assert_eq!(seen.completions, vec![(Q1_TEXT.to_string(), false)]);
    assert!(seen.sent.is_empty(), "no TxFrameSent: {:?}", seen.sent);
    assert!(
        seen.diagnostics
            .iter()
            .any(|(_, text, _)| text.contains("outside the configured amateur band plan")),
        "the band-plan gate names its cause: {:?}",
        seen.diagnostics
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// PAN-618 (AC14): a rig-off station whose method is not VOX (here `cat`
/// and the refused `parallel`) still mutes: no audio and no PTT call.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rig_off_non_vox_methods_still_mute_without_ptt() {
    for method in [
        pancetta_config::rig::PttMethod::Cat,
        pancetta_config::rig::PttMethod::Parallel,
    ] {
        let (mut c, _scratch, rig, _calls, key_downs) =
            start_rig_off_with_method(method.clone()).await;
        assert!(c.message_bus.rig_control_off.is_muted(), "{method:?}");
        let (seen, ptt_reads) = air_q1(&mut c, &rig).await;
        assert_eq!(seen.audio_msgs, 0, "{method:?}: no transmit audio");
        assert_eq!(seen.completions, vec![(Q1_TEXT.to_string(), false)]);
        assert!(
            ptt_reads.iter().all(|p| *p == Some(PttState::Off)),
            "{method:?}: the mock rig never keyed: {ptt_reads:?}"
        );
        assert!(
            seen.diagnostics
                .iter()
                .any(|(_, text, _)| text.contains("rig control is off")),
            "{method:?}: {:?}",
            seen.diagnostics
        );
        // The startup and teardown unkeys may reach the mock; a key-down
        // never does.
        assert_eq!(
            key_downs.load(Ordering::SeqCst),
            0,
            "{method:?}: no key-down"
        );
    }
}
