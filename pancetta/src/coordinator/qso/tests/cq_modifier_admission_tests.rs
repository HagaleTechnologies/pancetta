//! PAN-573: the coordinator gate for a manual directed CQ. A modifier is
//! admitted only when our callsign packs as a standard call and the real
//! encoder packs `CQ <modifier> <call> <grid>`; otherwise the CQ is refused
//! before queueing and the status line says why. A plain CQ and a remote CQ
//! are unchanged.
//!
//! Exercises the REAL `start_qso_component` message loop over the real
//! message bus, with the same harness shape as
//! `manual_capacity_admission_tests` (`--replay` so the real logbook is
//! never touched).
use super::super::ApplicationCoordinator;
use crate::message_bus::{ComponentId, ComponentMessage, MessageType, QsoMessage};
use pancetta_config::Config;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

type Rx = crossbeam_channel::Receiver<ComponentMessage>;

const REFUSAL_TAIL: &str =
    "cannot carry one. Clear the modifier (Shift+J, blank, Enter) to send a plain CQ.";

async fn test_coordinator() -> ApplicationCoordinator {
    let config = Config::default();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut coordinator = ApplicationCoordinator::new(
        config,
        None,
        true,                                                // no_audio
        true,                                                // headless
        None,                                                // no WAV
        Some(std::path::PathBuf::from("/some/capture/dir")), // --replay: never touch the real logbook
        None,                                                // no test-tx
        1500.0,
        shutdown,
        Vec::new(),                                             // no config warnings
        std::env::temp_dir().join("pancetta-test-config.toml"), // test-only config path
        true,                                                   // test-only: assume TOML
        None,                                                   // PAN-270: no session-home override
    )
    .await
    .expect("coordinator creation should succeed");

    coordinator.pancetta_home_override = Some(std::env::temp_dir().join(format!(
        "pancetta-test-home-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    )));

    coordinator
}

struct Harness {
    coordinator: ApplicationCoordinator,
    manager: pancetta_qso::QsoManager,
    tui: Rx,
    tx: Rx,
    _senders: Vec<crossbeam_channel::Sender<ComponentMessage>>,
}

async fn harness(callsign: &str) -> Harness {
    let mut coordinator = test_coordinator().await;
    {
        let mut cfg = coordinator.config.write().await;
        cfg.station.callsign = callsign.to_string();
        cfg.station.grid_square = "EM10".to_string();
        cfg.autonomous.max_concurrent_qsos = 4;
    }
    let bus = &coordinator.message_bus;
    let (tui_s, tui) = bus.create_channel(ComponentId::Tui).await.unwrap();
    let (tx_s, tx) = bus
        .create_channel(ComponentId::Ft8Transmitter)
        .await
        .unwrap();
    coordinator.start_qso_component().await.unwrap();
    let manager = coordinator.qso_manager_for_supervisor.clone().unwrap();
    Harness {
        coordinator,
        manager,
        tui,
        tx,
        _senders: vec![tui_s, tx_s],
    }
}

impl Harness {
    async fn start_cq(&self, cq_modifier: Option<&str>, remote_origin: bool) {
        self.coordinator
            .message_bus
            .send_message(ComponentMessage::new(
                ComponentId::Tui,
                ComponentId::Qso,
                MessageType::QsoMessage(QsoMessage::StartCq {
                    frequency: 1200,
                    tx_parity: None,
                    remote_origin,
                    remote_client_key_id: remote_origin.then(|| "peer".to_string()),
                    cq_modifier: cq_modifier.map(str::to_string),
                }),
                Instant::now(),
            ))
            .await
            .unwrap();
    }
}

/// Collect every message until one satisfies `pred` (or ~5 s pass), then
/// keep collecting until the channel has been quiet for 100 ms.
async fn collect_until(rx: &Rx, pred: impl Fn(&ComponentMessage) -> bool) -> Vec<ComponentMessage> {
    let mut out = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match rx.try_recv() {
            Ok(m) => {
                let hit = pred(&m);
                out.push(m);
                if hit {
                    out.extend(collect_quiet(rx, 100).await);
                    return out;
                }
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(10)).await,
        }
    }
    out
}

async fn collect_quiet(rx: &Rx, quiet_ms: u64) -> Vec<ComponentMessage> {
    let mut out = Vec::new();
    let mut idle_since = Instant::now();
    loop {
        match rx.try_recv() {
            Ok(m) => {
                out.push(m);
                idle_since = Instant::now();
            }
            Err(_) => {
                if idle_since.elapsed() >= Duration::from_millis(quiet_ms) {
                    return out;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

fn tx_texts(msgs: &[ComponentMessage]) -> Vec<&str> {
    msgs.iter()
        .filter_map(|m| match &m.message_type {
            MessageType::TransmitRequest { message_text, .. } => Some(message_text.as_str()),
            _ => None,
        })
        .collect()
}

fn status(m: &ComponentMessage) -> Option<&str> {
    match &m.message_type {
        MessageType::StatusUpdate { text, .. } => Some(text.as_str()),
        _ => None,
    }
}

fn statuses(msgs: &[ComponentMessage]) -> Vec<&str> {
    msgs.iter().filter_map(status).collect()
}

/// Scenario 1 at the coordinator, with a packable call: the QSO opens, the
/// status names the directed CQ, and the queued frame is the directed text.
#[tokio::test]
async fn directed_cq_opens_and_queues_the_text() {
    let h = harness("K5ARH").await;
    h.start_cq(Some("POTA"), false).await;
    let expected = "Calling CQ POTA — TX queued (1200 Hz)";
    let tui = collect_until(&h.tui, |m| status(m) == Some(expected)).await;
    let tx = collect_until(&h.tx, |m| tx_texts(std::slice::from_ref(m)).len() == 1).await;
    assert!(statuses(&tui).contains(&expected), "{:?}", statuses(&tui));
    assert!(
        tx_texts(&tx).contains(&"CQ POTA K5ARH EM10"),
        "the queued frame must be the directed CQ: {:?}",
        tx_texts(&tx)
    );
    assert_eq!(h.manager.active_qso_count().await, 1);
}

/// AC6: a call that cannot carry a modifier (K5TEST's four-letter suffix,
/// or a compound call) opens no QSO and gets the standard-callsign refusal.
#[tokio::test]
async fn nonstandard_call_with_modifier_is_refused_before_queueing() {
    for call in ["K5TEST", "PJ4/K5TEST"] {
        let h = harness(call).await;
        h.start_cq(Some("POTA"), false).await;
        let expected = format!("CQ POTA needs a standard callsign: {call} {REFUSAL_TAIL}");
        let tui = collect_until(&h.tui, |m| status(m) == Some(expected.as_str())).await;
        let tx = collect_quiet(&h.tx, 300).await;
        assert!(
            statuses(&tui).contains(&expected.as_str()),
            "{call}: {:?}",
            statuses(&tui)
        );
        assert!(
            tx_texts(&tx).is_empty(),
            "{call}: nothing may queue: {tx:?}"
        );
        assert_eq!(
            h.manager.active_qso_count().await,
            0,
            "{call}: no QSO opens"
        );
    }
}

/// AC6's other half: the same call with no modifier opens exactly as before
/// (the plain CQ never passes through the gate).
#[tokio::test]
async fn nonstandard_call_plain_cq_unchanged() {
    let h = harness("K5TEST").await;
    h.start_cq(None, false).await;
    let expected = "Calling CQ — TX queued (1200 Hz)";
    let tui = collect_until(&h.tui, |m| status(m) == Some(expected)).await;
    assert!(statuses(&tui).contains(&expected), "{:?}", statuses(&tui));
    assert_eq!(h.manager.active_qso_count().await, 1);
    let (_, progress) = h.manager.get_active_qsos().await.remove(0);
    assert_eq!(progress.messages[0].raw_text, "CQ K5TEST EM10");
    assert_eq!(progress.metadata.cq_modifier, None);
}

/// AC9: a remote-origin CQ (the station agent always sends no modifier)
/// renders the same plain text as before this change.
#[tokio::test]
async fn remote_start_cq_stays_plain() {
    let h = harness("K5ARH").await;
    h.start_cq(None, true).await;
    let expected = "Calling CQ — TX queued (1200 Hz)";
    let tui = collect_until(&h.tui, |m| status(m) == Some(expected)).await;
    assert!(statuses(&tui).contains(&expected), "{:?}", statuses(&tui));
    let (_, progress) = h.manager.get_active_qsos().await.remove(0);
    assert_eq!(progress.messages[0].raw_text, "CQ K5ARH EM10");
    assert!(progress.metadata.remote_origin);
}

/// The pure gate: a plain CQ passes untouched, a packable call is admitted
/// with the normalised modifier, and an invalid modifier states the rule.
#[test]
fn admit_directed_cq_table() {
    use super::admit_directed_cq;
    assert_eq!(admit_directed_cq(None, "K5TEST", Some("EM10")), Ok(None));
    assert_eq!(
        admit_directed_cq(Some(" dx "), "K5ARH", Some("EM10")),
        Ok(Some("DX".to_string()))
    );
    assert_eq!(
        admit_directed_cq(Some("123"), "K5ARH", None),
        Ok(Some("123".to_string()))
    );
    assert_eq!(
        admit_directed_cq(Some("TOOLONG"), "K5ARH", Some("EM10")),
        Err(pancetta_core::ft8_tokens::CQ_MODIFIER_RULE.to_string())
    );
    assert!(admit_directed_cq(Some("POTA"), "PJ4/K5TEST", Some("EM10")).is_err());
}

/// PAN-573: an autonomous refusal points at `autonomous.cq_direction`, never
/// at the manual Shift+J prompt, which does not change the autonomous value.
#[test]
fn autonomous_refusal_points_at_cq_direction_not_shift_j() {
    use super::{admit_directed_cq, autonomous_directed_cq_refusal};
    let refusal = admit_directed_cq(Some("DX"), "PJ4/K5TEST", Some("EM10")).unwrap_err();
    assert!(
        refusal.ends_with(REFUSAL_TAIL),
        "manual text unchanged: {refusal}"
    );
    let text = autonomous_directed_cq_refusal(&refusal);
    assert_eq!(
        text,
        "CQ DX needs a standard callsign: PJ4/K5TEST cannot carry one. \
         Clear autonomous.cq_direction to stop this warning (calling plain CQ)"
    );
    assert!(!text.contains("Shift+J"), "{text}");
}
