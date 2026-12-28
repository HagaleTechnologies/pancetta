//! PAN-565: the TX worker's Step 4d final pre-PTT gate drops a frame whose
//! unanswered partner was put on the never-call list after it was queued
//! (AC10, AC11).
use super::*;
use pancetta_core::never_call::{shared, NeverCallList};
use pancetta_core::slot::SlotParity;
use pancetta_qso::states::MessageType as Mt;
use pancetta_qso::{QsoManager, QsoManagerConfig};

fn manager() -> QsoManager {
    QsoManager::new(QsoManagerConfig {
        our_callsign: "K5TEST".into(),
        our_grid: Some("EM10".into()),
        ..Default::default()
    })
}

fn watch(manager: &QsoManager) -> tokio::sync::watch::Receiver<Option<pancetta_qso::QsoManager>> {
    let (_tx, rx) = tokio::sync::watch::channel(Some(manager.clone()));
    rx
}

#[tokio::test]
async fn never_call_gate_denies_unanswered_listed_partner() {
    let mut m = manager();
    let list = shared(NeverCallList::new());
    m.set_never_call_source(list.clone());
    let id = m
        .respond_to_cq_manual("DL1ABC".into(), 1500.0, Some(SlotParity::Even))
        .await
        .unwrap()
        .to_string();
    // Queued before the listing: resolved, then listed before the gate.
    let unanswered = resolve_unanswered_partner(Some(&id), &watch(&m)).await;
    assert_eq!(unanswered.as_ref().map(|(c, _)| c.as_str()), Some("DL1ABC"));
    assert_eq!(never_call_gate_denial(unanswered.as_ref()), None);
    list.write().unwrap().insert("DL1ABC").unwrap();
    assert_eq!(
        never_call_gate_denial(unanswered.as_ref()),
        Some(FinalGateDenial::NeverCall)
    );
    let (log, diag) = final_gate_denial_text(
        FinalGateDenial::NeverCall,
        Some(&id),
        SlotParity::Odd,
        "DL1ABC K5TEST EM10",
    );
    for text in [&log, &diag] {
        assert!(text.contains("final pre-PTT check"), "{text}");
        assert!(text.contains("never-call list"), "{text}");
    }
}

#[tokio::test]
async fn never_call_gate_allows_answered_partner() {
    let mut m = manager();
    let list = shared(NeverCallList::new());
    m.set_never_call_source(list.clone());
    let id = m
        .respond_to_cq_manual("DL1ABC".into(), 1500.0, Some(SlotParity::Even))
        .await
        .unwrap();
    m.process_message(
        Mt::SignalReport {
            to_station: "K5TEST".into(),
            from_station: "DL1ABC".into(),
            report: -12,
        },
        "K5TEST DL1ABC -12".into(),
        1500.0,
        Some(-12.0),
    )
    .await
    .unwrap();
    list.write().unwrap().insert("DL1ABC").unwrap();
    let unanswered = resolve_unanswered_partner(Some(&id.to_string()), &watch(&m)).await;
    assert!(unanswered.is_none(), "an answered contact finishes");
    assert_eq!(never_call_gate_denial(unanswered.as_ref()), None);
}

async fn open_at_close(m: &QsoManager) -> (pancetta_qso::QsoId, pancetta_qso::ManualCallOutcome) {
    m.respond_to_caller_with_outcome(
        "DL1ABC".into(),
        1500.0,
        Some(SlotParity::Even),
        pancetta_core::ResponseStep::SeventyThree,
        Some(-10.0),
        None,
        None,
        false,
        None,
    )
    .await
    .unwrap()
}

/// Codex P1 on PR #870: a manual open at the close is created `Completed`
/// with no answer from the partner. Its queued 73 is still checked, so a
/// listing made before it airs drops it.
#[tokio::test]
async fn never_call_gate_denies_unanswered_completed_open() {
    let mut m = manager();
    let list = shared(NeverCallList::new());
    m.set_never_call_source(list.clone());
    let (id, _) = open_at_close(&m).await;
    let progress = m.get_qso(id).await.unwrap();
    assert!(progress.state.is_terminal(), "{:?}", progress.state);
    assert!(!progress.partner_has_answered());
    let unanswered = resolve_unanswered_partner(Some(&id.to_string()), &watch(&m)).await;
    assert_eq!(unanswered.as_ref().map(|(c, _)| c.as_str()), Some("DL1ABC"));
    assert_eq!(never_call_gate_denial(unanswered.as_ref()), None);
    list.write().unwrap().insert("DL1ABC").unwrap();
    assert_eq!(
        never_call_gate_denial(unanswered.as_ref()),
        Some(FinalGateDenial::NeverCall)
    );
}

/// Self-review: once the close has aired the contact is logged, and the
/// auto 73 resend under its id is not a call (docs/DECISIONS/qso-engine.md,
/// PAN-565), so a later listing leaves it unchecked.
#[tokio::test]
async fn never_call_gate_leaves_a_logged_close_unchecked() {
    let mut m = manager();
    let list = shared(NeverCallList::new());
    m.set_never_call_source(list.clone());
    let (id, opened) = open_at_close(&m).await;
    let attempt = opened.attempt_id().expect("the open queued a 73");
    let payload = pancetta_qso::UnsentAttemptPayload {
        frequency_hz: 1500.0,
        remote_binding: None,
    };
    assert_eq!(
        m.confirm_completion_aired(
            id,
            Some(attempt),
            "",
            &payload,
            pancetta_core::time::UtcTimestamp::now()
        )
        .await,
        pancetta_qso::CompletionAired::Committed
    );
    list.write().unwrap().insert("DL1ABC").unwrap();
    assert!(
        resolve_unanswered_partner(Some(&id.to_string()), &watch(&m))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn never_call_gate_ignores_frames_without_a_partner() {
    let m = manager();
    // Manual/test TX with no QSO, an unknown id, and a CQ (no partner).
    assert!(resolve_unanswered_partner(None, &watch(&m)).await.is_none());
    assert!(resolve_unanswered_partner(Some("not-a-uuid"), &watch(&m))
        .await
        .is_none());
    let cq = m
        .start_cq(1500.0, Some(SlotParity::Even), false, None)
        .await
        .unwrap()
        .to_string();
    assert!(resolve_unanswered_partner(Some(&cq), &watch(&m))
        .await
        .is_none());
    assert_eq!(never_call_gate_denial(None), None);
}

#[test]
fn never_call_gate_fails_closed_on_poison() {
    let list = shared(NeverCallList::new());
    let poisoner = std::sync::Arc::clone(&list);
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.write().unwrap();
        panic!("poison the never-call lock");
    })
    .join();
    let unanswered = ("K1ABC".to_string(), list);
    assert_eq!(
        never_call_gate_denial(Some(&unanswered)),
        Some(FinalGateDenial::NeverCall)
    );
}

/// PAN-589 (AC14): the bundle mask marks only a member whose partner has
/// not answered and is listed now; an unlisted unanswered member stays.
#[tokio::test]
async fn bundle_mask_drops_only_unanswered_listed_members() {
    let mut m = manager();
    let list = shared(NeverCallList::new());
    m.set_never_call_source(list.clone());
    let listed = m
        .respond_to_cq_manual("DL1ABC".into(), 1500.0, Some(SlotParity::Even))
        .await
        .unwrap()
        .to_string();
    let unlisted = m
        .respond_to_cq_manual("K1ABC".into(), 1200.0, Some(SlotParity::Even))
        .await
        .unwrap()
        .to_string();
    let ids = vec![Some(listed), Some(unlisted)];
    // Resolved before the listing, as the worker resolves before the trim.
    let unanswered = resolve_unanswered_partners(&ids, &watch(&m)).await;
    assert_eq!(unanswered.len(), 2);
    assert_eq!(never_call_member_mask(&unanswered), vec![false, false]);
    list.write().unwrap().insert("DL1ABC").unwrap();
    assert_eq!(never_call_member_mask(&unanswered), vec![true, false]);
}

/// PAN-589 (AC14): a member whose partner answered (a contact in progress
/// finishes), a member with no `qso_id` and a CQ member are never marked,
/// even when every call is listed.
#[tokio::test]
async fn bundle_mask_leaves_answered_and_partnerless_members() {
    let mut m = manager();
    let list = shared(NeverCallList::new());
    m.set_never_call_source(list.clone());
    let answered = m
        .respond_to_cq_manual("DL1ABC".into(), 1500.0, Some(SlotParity::Even))
        .await
        .unwrap();
    m.process_message(
        Mt::SignalReport {
            to_station: "K5TEST".into(),
            from_station: "DL1ABC".into(),
            report: -12,
        },
        "K5TEST DL1ABC -12".into(),
        1500.0,
        Some(-12.0),
    )
    .await
    .unwrap();
    let cq = m
        .start_cq(1200.0, Some(SlotParity::Even), false, None)
        .await
        .unwrap()
        .to_string();
    list.write().unwrap().insert("DL1ABC").unwrap();
    list.write().unwrap().insert("K5TEST").unwrap();
    let ids = vec![Some(answered.to_string()), None, Some(cq)];
    let unanswered = resolve_unanswered_partners(&ids, &watch(&m)).await;
    assert!(unanswered.iter().all(Option::is_none), "{unanswered:?}");
    assert_eq!(
        never_call_member_mask(&unanswered),
        vec![false, false, false]
    );
}

/// PAN-589 (AC14): a poisoned list marks every member with an unanswered
/// partner (fails closed), and still leaves a partnerless member alone.
#[tokio::test]
async fn bundle_mask_fails_closed_on_poison() {
    let mut m = manager();
    let list = shared(NeverCallList::new());
    m.set_never_call_source(list.clone());
    let a = m
        .respond_to_cq_manual("DL1ABC".into(), 1500.0, Some(SlotParity::Even))
        .await
        .unwrap()
        .to_string();
    let b = m
        .respond_to_cq_manual("K1ABC".into(), 1200.0, Some(SlotParity::Even))
        .await
        .unwrap()
        .to_string();
    let ids = vec![Some(a), None, Some(b)];
    let unanswered = resolve_unanswered_partners(&ids, &watch(&m)).await;
    let poisoner = std::sync::Arc::clone(&list);
    let _ = std::thread::spawn(move || {
        let _guard = poisoner.write().unwrap();
        panic!("poison the never-call lock");
    })
    .join();
    assert!(list.is_poisoned());
    assert_eq!(never_call_member_mask(&unanswered), vec![true, false, true]);
}
