//! PAN-617: the readiness snapshot carries the `RigControlOff` mute cause
//! exactly while the rig-control-off mute is set.
use super::tests::sources;
use super::*;

/// PAN-617: a rig-off station's snapshot carries the `RigControlOff`
/// cause, which the strip renders as receive-only.
#[test]
fn snapshot_reports_rig_control_off() {
    let s = sources();
    s.rig_control_off.configure(true);
    assert_eq!(
        s.snapshot(false, false).tx_mute_causes,
        vec![TuiTxMuteCause::RigControlOff]
    );
    s.rig_control_off.configure(false);
    assert!(s.snapshot(false, false).tx_mute_causes.is_empty());
}
