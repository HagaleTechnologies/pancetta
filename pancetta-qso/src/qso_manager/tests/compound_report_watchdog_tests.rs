//! PAN-529: the report-stage watchdog keeps a QSO with one compound
//! callsign (representable as a type 1 hash22 frame) and retires one where
//! both callsigns are compound (not representable in any FT8 frame).
use super::*;
use jiff::SignedDuration;

fn test_config() -> QsoManagerConfig {
    QsoManagerConfig {
        our_callsign: "W1ABC".to_string(),
        our_grid: Some("FN42".to_string()),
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

/// PAN-529: a report to a single compound partner fits a type 1 frame,
/// so the watchdog keeps the QSO active in `SendingReport`.
#[tokio::test]
async fn report_stage_watchdog_allows_one_compound_callsign() {
    let mut config = test_config();
    config.timeouts.manual_call_max_calls = 1000;
    config.timeouts.manual_call_watchdog_minutes = 60;
    config.timeouts.repetitive_tx_timeout_secs = 100_000;
    let manager = QsoManager::new(config);

    let qso_id = manager
        .respond_to_cq_manual("YS/WE9G".to_string(), 14074000.0, None)
        .await
        .unwrap();
    let start = manager.get_qso(qso_id).await.unwrap().metadata.start_time;

    {
        let mut qsos = manager.qsos.write().await;
        let progress = qsos.get_mut(&qso_id).unwrap();
        progress.state = QsoState::SendingReport {
            their_callsign: "YS/WE9G".to_string(),
            their_report: Some(-10),
            our_report: -10,
            frequency: 14074000.0,
            started_at: start,
        };
    }

    manager
        .check_timeouts_at(start + SignedDuration::from_secs(1))
        .await;

    assert!(manager.get_qso(qso_id).await.is_ok());
}

#[tokio::test]
async fn report_stage_watchdog_retires_two_compound_callsigns() {
    let mut config = test_config();
    config.our_callsign = "VP2/W1XYZ".into();
    config.timeouts.manual_call_max_calls = 1000;
    config.timeouts.manual_call_watchdog_minutes = 60;
    config.timeouts.repetitive_tx_timeout_secs = 100_000;
    let manager = QsoManager::new(config);
    let qso_id = manager
        .respond_to_cq_manual("YS/WE9G".into(), 14074000.0, None)
        .await
        .unwrap();
    let start = manager.get_qso(qso_id).await.unwrap().metadata.start_time;
    {
        let mut qsos = manager.qsos.write().await;
        qsos.get_mut(&qso_id).unwrap().state = QsoState::SendingReport {
            their_callsign: "YS/WE9G".into(),
            their_report: Some(-10),
            our_report: -10,
            frequency: 14074000.0,
            started_at: start,
        };
    }
    manager
        .check_timeouts_at(start + SignedDuration::from_secs(1))
        .await;
    assert!(matches!(
        manager.get_qso(qso_id).await,
        Err(QsoManagerError::QsoNotFound { .. })
    ));
}
