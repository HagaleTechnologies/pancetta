//! PAN-563: the logged-contact alert reads a `MessageType::ContactLogged` that
//! the `QsoEvent::QsoCompleted` arm of `start_qso_component` sends to
//! `ComponentId::Autonomous`, once per contact, beside the "Recent QSOs"
//! outcome. A failed QSO sends none, and the band comes only from the QSO's
//! completed RF frequency (dial plus offset), never from the audio offset.
use super::super::ApplicationCoordinator;
use super::contact_logged;
use super::cqdx_upload_tests::metadata_with_call;
use crate::message_bus::{ComponentId, ComponentMessage, ContactLogged, MessageType, QsoOutcome};
use pancetta_config::Config;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;

type Rx = crossbeam_channel::Receiver<ComponentMessage>;

/// The rig dial the tests store in `operating_frequency_hz` (20 m FT8).
const DIAL_HZ: u64 = 14_074_000;
/// The audio offset the tests' QSOs run at.
const OFFSET_HZ: f64 = 1500.0;

#[test]
fn contact_logged_band_comes_from_rf_frequency_only() {
    let mut metadata = metadata_with_call(Some("DL1ABC"));

    metadata.completed_rf_frequency_hz = Some(14_075_500.0);
    let logged = contact_logged("DL1ABC", &metadata);
    assert_eq!(logged.band.as_deref(), Some("20m"));
    assert_eq!(logged.callsign, "DL1ABC");
    assert_eq!(logged.qso_uuid, metadata.qso_id.to_string());
    assert_eq!(logged.mode, "FT8");
    assert_eq!(logged.rst_sent, Some(-8));
    assert_eq!(logged.rst_received, Some(-12));

    metadata.completed_rf_frequency_hz = Some(7_075_500.0);
    assert_eq!(
        contact_logged("DL1ABC", &metadata).band.as_deref(),
        Some("40m")
    );

    // No dial was known: the audio-offset field must not name a band, even
    // when it holds a 20 m dial value.
    metadata.completed_rf_frequency_hz = None;
    metadata.frequency = 14_074_000.0;
    assert_eq!(contact_logged("DL1ABC", &metadata).band, None);

    // RF values outside every band (5 MHz sits between 80 m and 60 m; 1500 Hz
    // is an audio offset in the RF field) name no band.
    for hz in [5_000_000.0, 1_500.0] {
        metadata.completed_rf_frequency_hz = Some(hz);
        assert_eq!(
            contact_logged("DL1ABC", &metadata).band,
            None,
            "{hz} Hz is in no band"
        );
    }

    // Mode, reports and callsign are copied, not defaulted.
    metadata.completed_rf_frequency_hz = Some(14_075_500.0);
    metadata.mode = "FT4".to_string();
    metadata.reports.sent = Some(5);
    metadata.reports.received = None;
    let logged = contact_logged("OH2XYZ", &metadata);
    assert_eq!(logged.callsign, "OH2XYZ");
    assert_eq!(logged.mode, "FT4");
    assert_eq!(logged.rst_sent, Some(5));
    assert_eq!(logged.rst_received, None);
    assert_eq!(logged.qso_uuid, metadata.qso_id.to_string());
}

#[tokio::test]
async fn completed_qso_sends_one_contact_logged_to_autonomous() {
    let tmp = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_with_home(tmp.path()).await;
    let (_autonomous_tx, autonomous) = coordinator
        .message_bus
        .create_channel(ComponentId::Autonomous)
        .await
        .unwrap();
    coordinator
        .operating_frequency_hz
        .store(DIAL_HZ, Ordering::Relaxed);
    coordinator.start_qso_component().await.unwrap();
    wait_for_qso_consumer(&coordinator).await;
    let manager = manager_of(&coordinator);
    let mut events = manager.subscribe();

    complete_one_qso_at_offset(&manager).await;
    let completed = completed_metadata(&mut events).await;
    assert!(
        completed.completed_rf_frequency_hz.is_some(),
        "the stored dial must reach the manager, or no band can be known"
    );

    let logged = contact_logged_within(&autonomous, Duration::from_secs(3)).await;
    assert_eq!(
        logged.len(),
        1,
        "exactly one ContactLogged per completed QSO, got {logged:?}"
    );
    let logged = &logged[0];
    assert_eq!(logged.callsign, "K1DEF");
    assert_eq!(
        Some(logged.callsign.as_str()),
        completed.their_callsign.as_deref()
    );
    assert_eq!(logged.qso_uuid, completed.qso_id.to_string());
    assert_eq!(logged.mode, completed.mode);
    assert_eq!(logged.rst_sent, completed.reports.sent);
    assert_eq!(logged.rst_received, completed.reports.received);
    assert_eq!(logged.band, Some("20m".to_string()));
    coordinator.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_qso_sends_no_contact_logged() {
    let tmp = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_with_home(tmp.path()).await;
    let (_autonomous_tx, autonomous) = coordinator
        .message_bus
        .create_channel(ComponentId::Autonomous)
        .await
        .unwrap();
    let (_tui_tx, tui) = coordinator
        .message_bus
        .create_channel(ComponentId::Tui)
        .await
        .unwrap();
    coordinator
        .operating_frequency_hz
        .store(DIAL_HZ, Ordering::Relaxed);
    coordinator.start_qso_component().await.unwrap();
    wait_for_qso_consumer(&coordinator).await;
    let manager = manager_of(&coordinator);

    let id = manager
        .start_cq(OFFSET_HZ, None, false, None)
        .await
        .expect("start_cq should succeed");
    manager
        .process_message(
            pancetta_qso::MessageType::CqResponse {
                calling_station: "W1ABC".to_string(),
                responding_station: "K9FAIL".to_string(),
                grid: Some("EN52".to_string()),
            },
            "W1ABC K9FAIL EN52".to_string(),
            OFFSET_HZ,
            Some(-10.0),
        )
        .await
        .expect("CqResponse should be accepted");
    assert_eq!(
        manager
            .get_qso(id)
            .await
            .expect("the CQ that start_cq opened is still live")
            .metadata
            .their_callsign
            .as_deref(),
        Some("K9FAIL"),
        "the partner answered before the QSO fails"
    );
    manager
        .fail_qso(id, pancetta_qso::QsoFailureReason::UserCancelled)
        .await
        .expect("fail_qso should succeed");

    let outcome = recent_outcome_within(&tui, "K9FAIL", Duration::from_secs(3)).await;
    assert!(
        matches!(outcome.outcome, QsoOutcome::Failed(_)),
        "K9FAIL's Recent-QSOs outcome is a failure, got {outcome:?}"
    );
    // A ContactLogged sent from the same arm would follow the outcome within
    // the same event's handling; give it a moment before the drain.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let logged = drain_contact_logged(&autonomous);
    assert!(
        logged.is_empty(),
        "a failed QSO must send no ContactLogged, got {logged:?}"
    );
    coordinator.shutdown().await.unwrap();
}

/// A live (non-replay) coordinator rooted at `home`, station call W1ABC,
/// headless with no audio: `n1mm_udp_wiring_tests::coordinator_with_home`
/// without the N1MM setting.
async fn coordinator_with_home(home: &std::path::Path) -> ApplicationCoordinator {
    let mut config = Config::default();
    config.station.callsign = "W1ABC".to_string();
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut coordinator = ApplicationCoordinator::new(
        config,
        None,
        true, // no_audio
        true, // headless
        None, // no WAV
        None, // live, not --replay
        None, // no test-tx
        1500.0,
        shutdown,
        Vec::new(),
        home.join("pancetta.toml"),
        true,
        None, // PAN-270: no session-home override
    )
    .await
    .expect("coordinator creation should succeed");
    coordinator.pancetta_home_override = Some(home.to_path_buf());
    coordinator
}

fn manager_of(coordinator: &ApplicationCoordinator) -> pancetta_qso::QsoManager {
    coordinator
        .qso_manager_watch
        .borrow()
        .clone()
        .expect("QSO manager published")
}

async fn wait_for_qso_consumer(coordinator: &ApplicationCoordinator) {
    let mut ready = coordinator.qso_consumer_ready.subscribe();
    tokio::time::timeout(Duration::from_secs(30), ready.wait_for(|ready| *ready))
        .await
        .expect("QSO consumer startup timed out")
        .expect("QSO consumer readiness channel closed");
}

/// `replay_local_log_tests::complete_one_qso` at a real audio offset, so the
/// stored dial plus this offset gives a 20 m completed RF frequency.
async fn complete_one_qso_at_offset(manager: &pancetta_qso::QsoManager) {
    manager
        .start_cq(OFFSET_HZ, None, false, None)
        .await
        .expect("start_cq should succeed");

    manager
        .process_message(
            pancetta_qso::MessageType::CqResponse {
                calling_station: "W1ABC".to_string(),
                responding_station: "K1DEF".to_string(),
                grid: Some("FN31".to_string()),
            },
            "W1ABC K1DEF FN31".to_string(),
            OFFSET_HZ,
            Some(-10.0),
        )
        .await
        .expect("CqResponse should be accepted");
    manager
        .process_message(
            pancetta_qso::MessageType::ReportAck {
                to_station: "W1ABC".to_string(),
                from_station: "K1DEF".to_string(),
                report: -12,
            },
            "W1ABC K1DEF R-12".to_string(),
            OFFSET_HZ,
            Some(-11.0),
        )
        .await
        .expect("ReportAck should be accepted");
    manager
        .process_message(
            pancetta_qso::MessageType::SeventyThree {
                to_station: "W1ABC".to_string(),
                from_station: "K1DEF".to_string(),
            },
            "W1ABC K1DEF 73".to_string(),
            OFFSET_HZ,
            Some(-11.0),
        )
        .await
        .expect("73 should be accepted");
}

/// The metadata of the next `QsoEvent::QsoCompleted` on `events`.
async fn completed_metadata(
    events: &mut tokio::sync::broadcast::Receiver<pancetta_qso::QsoEvent>,
) -> pancetta_qso::QsoMetadata {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            match events.recv().await {
                Ok(pancetta_qso::QsoEvent::QsoCompleted { metadata, .. }) => return metadata,
                Ok(_) | Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => panic!("QSO event channel closed"),
            }
        }
    })
    .await
    .expect("QsoCompleted within 3 s")
}

/// Every `ContactLogged` already queued on `receiver`; other message types
/// (the completion's `WatchlistEdit` unpin, for one) are skipped.
fn drain_contact_logged(receiver: &Rx) -> Vec<ContactLogged> {
    let mut logged = Vec::new();
    while let Ok(message) = receiver.try_recv() {
        if let MessageType::ContactLogged(contact) = message.message_type {
            logged.push(contact);
        }
    }
    logged
}

/// Every `ContactLogged` that reaches `receiver` within `window`.
async fn contact_logged_within(receiver: &Rx, window: Duration) -> Vec<ContactLogged> {
    let deadline = tokio::time::Instant::now() + window;
    let mut logged = Vec::new();
    while tokio::time::Instant::now() < deadline {
        logged.extend(drain_contact_logged(receiver));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    logged.extend(drain_contact_logged(receiver));
    logged
}

/// The first `RecentQsoOutcome` for `call` on the Tui channel within `window`.
async fn recent_outcome_within(
    tui: &Rx,
    call: &str,
    window: Duration,
) -> crate::message_bus::RecentQsoOutcome {
    let deadline = tokio::time::Instant::now() + window;
    loop {
        while let Ok(message) = tui.try_recv() {
            if let MessageType::RecentQsoOutcome(outcome) = message.message_type {
                if outcome.callsign == call {
                    return outcome;
                }
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no RecentQsoOutcome for {call} on the Tui channel within {window:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
