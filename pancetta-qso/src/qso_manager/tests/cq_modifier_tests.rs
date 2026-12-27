//! PAN-573: a directed CQ (`CQ DX`, `CQ POTA`, `CQ 123`) opened by hand, or
//! by the autonomous `cq_direction` path, keeps its modifier on the opening
//! frame, every per-slot repeat and an operator nudge, and still advances
//! when a station answers.
use super::*;
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;

const OUR: &str = "K5TEST";
const CALLER: &str = "K1DEF";
const FREQ: f64 = 1200.0;

fn test_config() -> QsoManagerConfig {
    QsoManagerConfig {
        our_callsign: OUR.to_string(),
        our_grid: Some("EM10".to_string()),
        timeouts: TimeoutConfig::default(),
        contest_mode: None,
        contest_scoring: None,
        auto_sequence: AutoSequenceConfig::default(),
        duplicate_checking: DuplicateCheckConfig::default(),
        hound: HoundRegions::default(),
        active_mode: default_active_mode(),
        activation: crate::sig_reference::ActivationReference::default(),
    }
}

#[derive(Clone)]
struct PinnedClock(Arc<std::sync::Mutex<UtcTimestamp>>);
impl PinnedClock {
    fn new() -> Self {
        Self(Arc::new(std::sync::Mutex::new(
            pancetta_core::time::slot_grid_origin(),
        )))
    }
    fn source(&self) -> pancetta_core::time::UtcClock {
        let c = self.0.clone();
        Arc::new(move || *c.lock().unwrap())
    }
}

/// A manager on a pinned clock with the TX offset in Auto, so an operator
/// nudge commits (the same setup the stall-detection tests use).
fn nudgeable_manager() -> QsoManager {
    let mut m = QsoManager::with_clock_for_test(test_config(), PinnedClock::new().source());
    m.set_tx_freq_mode_source(Arc::new(std::sync::atomic::AtomicU8::new(
        pancetta_core::TxFreqMode::Auto.as_u8(),
    )));
    m
}

fn render(message: &MessageType) -> String {
    crate::exchange::MessageExchange::new(OUR.to_string())
        .generate_message(message)
        .unwrap()
}

fn sent_texts(rx: &mut broadcast::Receiver<QsoEvent>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        if let QsoEvent::MessageToSend { message, .. } = ev {
            out.push(render(&message));
        }
    }
    out
}

/// Scenario 1, engine level: our call K5TEST, grid EM10, modifier POTA →
/// the queued message is exactly `CQ POTA K5TEST EM10`.
#[tokio::test]
async fn cq_with_modifier_renders_the_ticket_text() {
    let manager = QsoManager::new(test_config());
    let mut rx = manager.subscribe();
    let qso_id = manager
        .start_cq_manual(FREQ, None, false, None, Some("POTA".to_string()))
        .await
        .unwrap();
    assert_eq!(sent_texts(&mut rx), vec!["CQ POTA K5TEST EM10".to_string()]);
    let progress = manager.get_qso(qso_id).await.unwrap();
    assert!(matches!(progress.state, QsoState::CallingCq { .. }));
    assert_eq!(progress.metadata.cq_modifier.as_deref(), Some("POTA"));
    assert_eq!(progress.messages[0].raw_text, "CQ POTA K5TEST EM10");
}

/// Scenario 4's tail and the I22 guard: with no modifier the opening is
/// byte-identical to the plain CQ sent before PAN-573.
#[tokio::test]
async fn plain_cq_renders_as_today() {
    let manager = QsoManager::new(test_config());
    let mut rx = manager.subscribe();
    let qso_id = manager
        .start_cq_manual(FREQ, None, false, None, None)
        .await
        .unwrap();
    assert_eq!(sent_texts(&mut rx), vec!["CQ K5TEST EM10".to_string()]);
    let progress = manager.get_qso(qso_id).await.unwrap();
    assert_eq!(progress.metadata.cq_modifier, None);
    let json = serde_json::to_string(&progress.messages[0].message_type).unwrap();
    assert!(
        !json.contains("modifier"),
        "a plain CQ must serialize as before: {json}"
    );
}

/// Scenario 2: an unanswered manual `CQ DX K5TEST EM10` repeats with the
/// same text on the next slot, and an operator nudge re-emits it too.
#[tokio::test]
async fn repeat_and_nudge_keep_the_modifier() {
    let manager = nudgeable_manager();
    let mut rx = manager.subscribe();
    let qso_id = manager
        .start_cq_manual(FREQ, None, false, None, Some("DX".to_string()))
        .await
        .unwrap();
    assert_eq!(sent_texts(&mut rx), vec!["CQ DX K5TEST EM10".to_string()]);

    let last_call_at = manager
        .get_qso(qso_id)
        .await
        .unwrap()
        .metadata
        .last_call_at
        .unwrap();
    manager
        .rearm_manual_calls_at(last_call_at + SignedDuration::from_secs(15))
        .await;
    assert_eq!(
        sent_texts(&mut rx),
        vec!["CQ DX K5TEST EM10".to_string()],
        "the next-slot repeat must keep the modifier"
    );

    manager
        .apply_tx_offset_switch(qso_id, FREQ + 300.0, OffsetRelocationOrigin::OperatorForced)
        .await
        .expect("an operator nudge commits on a CallingCq QSO");
    let after_nudge = sent_texts(&mut rx);
    assert!(
        !after_nudge.is_empty(),
        "an operator nudge retransmits the CQ"
    );
    assert!(
        after_nudge.iter().all(|t| t == "CQ DX K5TEST EM10"),
        "the nudge retransmit must keep the modifier: {after_nudge:?}"
    );
}

/// Our own directed CQ is still recognised: a station answering it moves
/// the QSO to WaitingForReport and our report goes out.
#[tokio::test]
async fn directed_cq_still_advances_when_answered() {
    let manager = QsoManager::new(test_config());
    let mut rx = manager.subscribe();
    let qso_id = manager
        .start_cq_manual(FREQ, None, false, None, Some("POTA".to_string()))
        .await
        .unwrap();
    let _ = sent_texts(&mut rx);
    manager
        .process_message(
            MessageType::CqResponse {
                calling_station: OUR.to_string(),
                responding_station: CALLER.to_string(),
                grid: Some("FN31".to_string()),
            },
            format!("{OUR} {CALLER} FN31"),
            FREQ,
            Some(-9.0),
        )
        .await
        .unwrap();
    let progress = manager.get_qso(qso_id).await.unwrap();
    assert!(
        matches!(progress.state, QsoState::WaitingForReport { .. }),
        "an answer to a directed CQ must advance it, got {:?}",
        progress.state
    );
    let sent = sent_texts(&mut rx);
    assert!(
        sent.iter()
            .any(|t| t.starts_with(&format!("{CALLER} {OUR} "))),
        "our report to the caller must be emitted: {sent:?}"
    );
}

/// D4: a modifier the encoder cannot pack is refused before any QSO opens.
#[tokio::test]
async fn non_packable_modifier_is_refused_at_open() {
    let manager = QsoManager::new(test_config());
    for bad in ["TOOLONG", "12", "dx"] {
        let err = manager
            .start_cq_manual(FREQ, None, false, None, Some(bad.to_string()))
            .await
            .expect_err("a non-packable modifier must be refused");
        assert!(
            matches!(err, QsoManagerError::Configuration { .. }),
            "{bad}"
        );
        let err = manager
            .start_cq_with_id(
                Uuid::new_v4(),
                FREQ,
                None,
                false,
                None,
                Some(bad.to_string()),
            )
            .await
            .expect_err("the autonomous opening refuses it too");
        assert!(
            matches!(err, QsoManagerError::Configuration { .. }),
            "{bad}"
        );
    }
    assert!(manager.get_active_qsos().await.is_empty());
}

/// AC8 engine half: the autonomous self-CQ opening carries the direction.
#[tokio::test]
async fn autonomous_opening_carries_the_direction() {
    let manager = QsoManager::new(test_config());
    let mut rx = manager.subscribe();
    let qso_id = manager
        .start_cq_with_id(
            Uuid::new_v4(),
            FREQ,
            None,
            false,
            None,
            Some("DX".to_string()),
        )
        .await
        .unwrap();
    assert_eq!(sent_texts(&mut rx), vec!["CQ DX K5TEST EM10".to_string()]);
    assert_eq!(
        manager
            .get_qso(qso_id)
            .await
            .unwrap()
            .metadata
            .cq_modifier
            .as_deref(),
        Some("DX")
    );
}
