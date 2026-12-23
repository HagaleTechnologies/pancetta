//! PAN-571: transmit, QSO and status events each print one line.

use super::session_tests::{banner, front_end, lines};
use super::*;
use crate::app::TxQueueItem;

fn item(text: &str) -> TxQueueItem {
    TxQueueItem {
        text: text.to_string(),
        freq_hz: 1500.0,
        qso_id: None,
        deferred: false,
    }
}

#[tokio::test]
async fn tx_edges_and_sending_text_print_one_line_each() {
    let (mut fe, _rx, _) = front_end().await;
    let now = Instant::now();
    fe.on_message(TuiMessage::TxStatus { active: false }, now)
        .await;
    fe.on_message(TuiMessage::TxStatus { active: true }, now)
        .await;
    fe.on_message(TuiMessage::TxStatus { active: true }, now)
        .await;
    for _ in 0..2 {
        fe.on_message(
            TuiMessage::TxQueueUpdate {
                sending: Some(item("DL1ABC K5ARH EM12")),
                queued: vec![],
            },
            now,
        )
        .await;
    }
    fe.on_message(TuiMessage::TxStatus { active: false }, now)
        .await;
    fe.on_message(TuiMessage::TxStatus { active: false }, now)
        .await;
    let out = lines(fe);
    assert_eq!(
        out,
        [
            "transmit started",
            "sending DL1ABC K5ARH EM12",
            "transmit ended"
        ]
    );
}

#[tokio::test]
async fn qso_steps_print_once_per_change() {
    let (mut fe, _rx, _) = front_end().await;
    let now = Instant::now();
    let update = |state: &str, idx: usize| TuiMessage::ActiveQsosUpdate {
        qsos: vec![banner("DL1ABC", state, idx)],
        pending_calls: vec![],
    };
    fe.on_message(update("Calling", 0), now).await;
    fe.on_message(update("Calling", 0), now).await;
    fe.on_message(update("Sending Report", 2), now).await;
    fe.on_message(update("Sending Report", 2), now).await;
    fe.on_message(
        TuiMessage::ActiveQsosUpdate {
            qsos: vec![],
            pending_calls: vec![],
        },
        now,
    )
    .await;
    let out = lines(fe);
    assert_eq!(
        out,
        [
            "QSO with DL1ABC started: Calling, step 1 of 5: grid",
            "QSO with DL1ABC: Sending Report, step 3 of 5: R-report",
        ]
    );
}

#[tokio::test]
async fn qso_history_prints_complete_or_ended() {
    let (mut fe, _rx, _) = front_end().await;
    let now = Instant::now();
    fe.on_message(
        TuiMessage::QsoHistoryEntry {
            call_sign: "DL1ABC".into(),
            band: "20M".into(),
            success: true,
            reason: None,
            completed_at: pancetta_core::time::UtcTimestamp::now(),
        },
        now,
    )
    .await;
    fe.on_message(
        TuiMessage::QsoHistoryEntry {
            call_sign: "JA1XYZ".into(),
            band: "20M".into(),
            success: false,
            reason: Some("no reply \u{2014} timed out".into()),
            completed_at: pancetta_core::time::UtcTimestamp::now(),
        },
        now,
    )
    .await;
    let out = lines(fe);
    assert_eq!(
        out,
        [
            "QSO with DL1ABC on 20M complete",
            "QSO with JA1XYZ on 20M ended: no reply - timed out",
        ]
    );
}

#[tokio::test]
async fn repeated_status_text_prints_once_per_component() {
    let (mut fe, _rx, _) = front_end().await;
    let now = Instant::now();
    let status = |component: &str, text: &str, level| TuiMessage::StatusUpdate {
        component: component.into(),
        status: text.into(),
        level,
    };
    use pancetta_core::DiagnosticLevel::{Error, Info, Warn};
    for _ in 0..3 {
        fe.on_message(status("Autonomous", "Listening", Info), now)
            .await;
    }
    fe.on_message(status("Rig", "Listening", Warn), now).await;
    fe.on_message(status("Autonomous", "Calling CQ", Info), now)
        .await;
    fe.on_message(status("Audio", "\u{26a0} output stalled", Error), now)
        .await;
    fe.on_message(
        TuiMessage::TxPolicyUpdate {
            policy: pancetta_core::TxPolicy::Full,
        },
        now,
    )
    .await;
    fe.on_message(
        TuiMessage::TxPolicyUpdate {
            policy: pancetta_core::TxPolicy::Full,
        },
        now,
    )
    .await;
    let out = lines(fe);
    assert_eq!(
        out,
        [
            "Listening",
            "warning: Listening",
            "Calling CQ",
            "error: output stalled",
            "transmit policy full",
        ]
    );
}

#[tokio::test]
async fn a_repeated_refusal_after_a_typed_command_is_read_again() {
    let (mut fe, _rx, _) = front_end().await;
    let now = Instant::now();
    use pancetta_core::DiagnosticLevel::Warn;
    let refusal = || TuiMessage::StatusUpdate {
        component: "TX".into(),
        status: "Can't start CQ \u{2014} TX policy is Disabled (press g for Full)".into(),
        level: Warn,
    };
    let coded = || TuiMessage::CodedStatusUpdate {
        component: "TX".into(),
        status: "Can't call DL1ABC".into(),
        level: Warn,
        code: 7,
    };
    fe.on_input(InputEvent::Line("cq".to_string()));
    fe.on_message(refusal(), now).await;
    fe.on_message(coded(), now).await;
    // Unsolicited repeats with no command between them stay quiet.
    fe.on_message(refusal(), now).await;
    fe.on_message(coded(), now).await;
    // A second command's identical answer is read again.
    fe.on_input(InputEvent::Line("cq".to_string()));
    fe.on_message(refusal(), now).await;
    fe.on_message(coded(), now).await;
    // Typed lines that send nothing keep the de-duplication.
    fe.on_input(InputEvent::Line("help".to_string()));
    let help_lines = text::help_lines(&fe.app).len();
    fe.on_message(refusal(), now).await;
    let out = lines(fe);
    let refusal_line = "warning: Can't start CQ - TX policy is Disabled (press g for Full)";
    let coded_line = "warning: Can't call DL1ABC";
    assert_eq!(out.len(), 4 + help_lines, "{out:?}");
    assert_eq!(
        out[..4],
        [refusal_line, coded_line, refusal_line, coded_line]
    );
}
