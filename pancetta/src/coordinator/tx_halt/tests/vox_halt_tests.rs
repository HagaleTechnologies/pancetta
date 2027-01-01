// PAN-618: the station-wide halt generation a VOX output ring gates on.
use super::TxHaltHandles;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;

#[test]
fn halt_bumps_the_vox_generation_once_per_halt() {
    let h = TxHaltHandles {
        abort_current_tx: Arc::new(AtomicBool::new(false)),
        autonomous_enabled: Arc::new(AtomicBool::new(true)),
        tx_policy: Arc::new(AtomicU8::new(pancetta_core::TxPolicy::Full.as_u8())),
        vox_halt_generation: Arc::new(std::sync::atomic::AtomicU64::new(0)),
    };
    h.halt();
    assert_eq!(h.vox_halt_generation.load(Ordering::Acquire), 1);
    h.halt();
    assert_eq!(h.vox_halt_generation.load(Ordering::Acquire), 2);
}
