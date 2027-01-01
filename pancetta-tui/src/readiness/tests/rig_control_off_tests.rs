//! PAN-617: rig control off reads receive-only, never TX READY, and the
//! readiness list names the reason.
use super::tests::{app, health, snapshot};
use super::*;

/// PAN-617: rig control off reads receive-only, never TX READY.
#[tokio::test]
async fn verdict_is_rx_only_when_rig_control_off() {
    let mut app = app().await;
    app.pipeline_health = Some(health(true, None));
    app.station_readiness = Some(snapshot(&[TxMuteCause::RigControlOff]));
    assert_eq!(verdict(&app), Verdict::RxOnly);
    assert_ne!(verdict(&app), Verdict::Ready);
    // A real fault still wins the verdict.
    app.station_readiness = Some(snapshot(&[
        TxMuteCause::AudioOutputDead,
        TxMuteCause::RigControlOff,
    ]));
    assert_eq!(verdict(&app), Verdict::Held);
}

/// PAN-617: the readiness list says why the station is receive-only.
#[tokio::test]
async fn rig_control_off_notice_item() {
    let mut app = app().await;
    app.station_readiness = Some(snapshot(&[TxMuteCause::RigControlOff]));
    let items = readiness_items(&app);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0].key, ReadinessKey::RigControlOff);
    assert_eq!(items[0].severity, Severity::Notice);
    assert_eq!(items[0].label, "◌ RIG CONTROL OFF");
    assert_eq!(
        items[0].detail,
        "Rig control is off — TX muted, no PTT and no transmit audio. Enable [rig.interface] \
         to transmit. (Dev opt-ins: PANCETTA_MOCK_RIG=1, --test-tx.)"
    );
}
