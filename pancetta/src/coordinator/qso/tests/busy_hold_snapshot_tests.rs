//! PAN-572: a manual call held while its DX is busy reads
//! "waiting, DX busy" in the active-QSO snapshot.

use super::{build_active_qso_snapshot, DxActivityMap, PendingManualCalls};
use jiff::SignedDuration;
use pancetta_core::time::UtcTimestamp;
use std::sync::atomic::{AtomicI64, AtomicU64};
use std::sync::Arc;

async fn snapshot_after_busy_decode(hold: bool) -> crate::message_bus::ActiveQsoSnapshotItem {
    let config = pancetta_qso::QsoManagerConfig {
        our_callsign: "W1ABC".into(),
        our_grid: Some("FN42".into()),
        timeouts: pancetta_qso::TimeoutConfig {
            hold_when_busy: hold,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut manager = pancetta_qso::QsoManager::new(config);
    manager.set_dial_frequency_source(Arc::new(AtomicU64::new(14_074_000)));
    let opened = UtcTimestamp::now();
    let id = manager
        .respond_to_cq_manual("ZL1ABC".into(), 1500.0, None)
        .await
        .unwrap();
    manager
        .process_message(
            pancetta_qso::MessageType::SignalReport {
                to_station: "K1AAA".into(),
                from_station: "ZL1ABC".into(),
                report: -12,
            },
            "K1AAA ZL1ABC -12".into(),
            1500.0,
            Some(-12.0),
        )
        .await
        .unwrap();
    manager
        .rearm_manual_calls_at(opened + SignedDuration::from_secs(15))
        .await;
    assert_eq!(
        manager.busy_held_qso_ids().await.contains(&id),
        hold,
        "held exactly when the flag is on"
    );
    let dx_activity: DxActivityMap = Arc::new(std::sync::RwLock::new(Default::default()));
    let pending: PendingManualCalls = Arc::new(tokio::sync::Mutex::new(Default::default()));
    let clock =
        pancetta_core::SlotClock::system(Arc::new(AtomicI64::new(pancetta_qso::DEFAULT_SLOT_NS)));
    let (items, _) = build_active_qso_snapshot(&manager, &dx_activity, &pending, &clock).await;
    assert_eq!(items.len(), 1);
    let item = items.into_iter().next().unwrap();
    assert_eq!(item.qso_id, id.to_string());
    item
}

#[tokio::test]
async fn held_call_row_shows_waiting_dx_busy() {
    let item = snapshot_after_busy_decode(true).await;
    assert_eq!(item.state, "waiting, DX busy");
    assert_eq!(item.now_line, "waiting, DX busy");
    assert_eq!(item.next_line, "call when the DX is free");
}

#[tokio::test]
async fn unheld_call_row_is_unchanged() {
    let item = snapshot_after_busy_decode(false).await;
    assert_eq!(item.state, "→ called");
    assert_ne!(item.next_line, "call when the DX is free");
}
