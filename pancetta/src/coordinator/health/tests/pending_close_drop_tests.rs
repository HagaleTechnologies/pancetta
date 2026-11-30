//! PAN-391: a supervisor drop bars a pending close from reopening.
use crate::message_bus::ComponentId;
use pancetta_core::slot::SlotParity;
use pancetta_core::ResponseStep;
use pancetta_qso::{RevertedTo, UnsentCompletion};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

#[tokio::test]
async fn hamlib_crash_then_unsent_report_retires_the_pending_close() {
    let mut coordinator = super::supervisor_tests::test_coordinator().await;
    coordinator.config.write().await.station.callsign = "K1TEST".into();
    let (_tx, rx) = coordinator
        .message_bus
        .create_channel(ComponentId::Ft8Transmitter)
        .await
        .unwrap();
    std::mem::forget(rx);
    coordinator.start_qso_component().await.unwrap();
    let mut manager = coordinator.qso_manager_for_supervisor.clone().unwrap();
    manager.attach_database(Arc::new(
        pancetta_qso::async_database::QsoDatabase::new_in_memory()
            .await
            .unwrap(),
    ));
    manager.set_dial_frequency_source(Arc::new(AtomicU64::new(14_074_000)));
    let (id, _) = manager
        .respond_to_caller_with_outcome(
            "K9ZZ".into(),
            1500.0,
            Some(SlotParity::Even),
            ResponseStep::ReportAck,
            Some(-8.0),
            Some(-4),
            None,
            false,
            None,
        )
        .await
        .unwrap();
    let (_, advanced) = manager
        .respond_to_caller_with_outcome(
            "K9ZZ".into(),
            1500.0,
            Some(SlotParity::Even),
            ResponseStep::SeventyThree,
            Some(-8.0),
            Some(-4),
            None,
            false,
            None,
        )
        .await
        .unwrap();
    let attempt = advanced.attempt_id().unwrap();
    let handle = tokio::spawn(async {
        panic!("injected Hamlib crash");
        #[allow(unreachable_code)]
        Ok(())
    });
    coordinator
        .named_task_handles
        .push((ComponentId::Hamlib, handle));
    tokio::time::sleep(Duration::from_millis(50)).await;
    coordinator.check_task_handles().await;
    assert_eq!(
        manager.resolve_unsent_completion(id, Some(attempt)).await,
        UnsentCompletion::Reverted(RevertedTo::Retired)
    );
}
