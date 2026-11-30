//! PAN-451: a decode received during a hop observes the dial after retune.
use super::new_caller_policy_tests::LoopHarness;
use super::*;

#[tokio::test]
async fn reply_arriving_during_a_hop_is_dropped_as_an_old_band_decode() {
    let h = LoopHarness::new(None, false, 0).await;
    h.present();
    let id = h
        .manager
        .respond_to_cq_manual("W1ABC".into(), 1500.0, None)
        .await
        .unwrap();
    assert!(
        super::super::spot_call::exchange_in_progress(Some(h.manager.clone()))
            .await
            .is_empty()
    );
    let hop = h.coordinator.qso_transition_gate.clone().lock_owned().await;
    h.decode("K5ARH W1ABC -12", 100, 14_074_000).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        super::super::spot_call::exchange_in_progress(Some(h.manager.clone()))
            .await
            .is_empty(),
        "the QSO loop waits for the hop before it applies the reply"
    );
    h.coordinator
        .operating_frequency_hz
        .store(18_100_000, Ordering::Relaxed);
    drop(hop);
    h.barrier().await;
    assert!(
        super::super::spot_call::exchange_in_progress(Some(h.manager.clone()))
            .await
            .is_empty()
    );
    assert!(matches!(
        h.manager.get_qso(id).await.unwrap().state,
        pancetta_qso::QsoState::RespondingToCq { .. }
    ));
}
