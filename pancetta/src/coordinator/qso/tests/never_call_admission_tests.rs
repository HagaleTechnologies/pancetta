//! PAN-565: automatic answers and failure text for the never-call list
//! (AC4, AC12).
use super::{failure_reason_text, maybe_answer_caller, skip_diagnostic, SkipSite};
use crate::message_bus::MessageBus;
use pancetta_core::never_call::{shared, NeverCallList};
use pancetta_core::slot::SlotParity;
use pancetta_core::TxPolicy;
use pancetta_qso::states::MessageType as Mt;
use pancetta_qso::{QsoEvent, QsoManager, QsoManagerConfig};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize};
use std::sync::RwLock;

const OUR: &str = "K5TEST";

async fn manager(never_call: &[&str]) -> QsoManager {
    let mut m = QsoManager::new(QsoManagerConfig {
        our_callsign: OUR.to_string(),
        our_grid: Some("EM10".to_string()),
        ..Default::default()
    });
    m.set_never_call_source(shared(NeverCallList::from_entries(
        never_call.iter().copied(),
    )));
    m.start().await.expect("manager start");
    m
}

async fn answer(manager: &QsoManager, msg: &Mt) {
    let bus = MessageBus::new(1000).expect("bus");
    maybe_answer_caller(
        msg,
        OUR,
        1200.0,
        Some(SlotParity::Even),
        -10.0,
        manager,
        &AtomicU8::new(TxPolicy::Full.as_u8()),
        pancetta_config::UnattendedPolicy::Off,
        true,
        3,
        &bus,
        &AtomicBool::new(false),
        &AtomicUsize::new(5),
        &RwLock::new(HashSet::new()),
    )
    .await;
}

fn sends(rx: &mut tokio::sync::broadcast::Receiver<QsoEvent>) -> usize {
    let mut n = 0;
    while let Ok(ev) = rx.try_recv() {
        n += usize::from(matches!(ev, QsoEvent::MessageToSend { .. }));
    }
    n
}

#[tokio::test]
async fn listed_caller_gets_no_automatic_answer() {
    let m = manager(&["DL1ABC"]).await;
    let mut rx = m.subscribe();
    answer(
        &m,
        &Mt::CqResponse {
            calling_station: OUR.into(),
            responding_station: "DL1ABC".into(),
            grid: Some("JO31".into()),
        },
    )
    .await;
    assert_eq!(m.active_qso_count().await, 0);
    assert_eq!(sends(&mut rx), 0);
    let d = skip_diagnostic(SkipSite::AutoAnswerNeverCall {
        callsign: "DL1ABC".into(),
        entry: "DL1ABC".into(),
    });
    assert_eq!(d.text, "Not answering DL1ABC — on never-call list");
    assert_eq!(d.level, pancetta_core::DiagnosticLevel::Info);

    // An unlisted caller is still answered.
    answer(
        &m,
        &Mt::CqResponse {
            calling_station: OUR.into(),
            responding_station: "K1ABC".into(),
            grid: Some("FN42".into()),
        },
    )
    .await;
    assert_eq!(m.active_qso_count().await, 1);
}

/// The automatic answer runs outside the autonomous operator, so the
/// refusal holds whatever `autonomous.enabled` says; a bare report and a
/// prefix entry are refused too.
#[tokio::test]
async fn listed_caller_is_refused_with_autonomous_off_too() {
    let m = manager(&["X9*"]).await;
    let mut rx = m.subscribe();
    answer(
        &m,
        &Mt::SignalReport {
            to_station: OUR.into(),
            from_station: "X91AA".into(),
            report: -12,
        },
    )
    .await;
    assert_eq!(m.active_qso_count().await, 0);
    assert_eq!(sends(&mut rx), 0);
    let d = skip_diagnostic(SkipSite::AutoAnswerNeverCall {
        callsign: "X91AA".into(),
        entry: "X9*".into(),
    });
    assert_eq!(d.text, "Not answering X91AA — on never-call list (X9*)");
}

#[test]
fn failure_text_for_never_call() {
    assert_eq!(
        failure_reason_text(&pancetta_qso::QsoFailureReason::NeverCall),
        "on never-call list"
    );
}
