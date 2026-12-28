use pancetta_core::{slot::SlotParity, time::UtcTimestamp, ResponseStep};
use pancetta_qso::{
    AdifLogWriter, AdifProcessor, CallInitiation, CompletionAired, MessageType, QsoDatabase,
    QsoEvent, QsoManager, QsoManagerConfig, QsoMetadata, UnsentAttemptPayload,
};
use std::sync::{atomic::AtomicU64, Arc};

fn manager() -> QsoManager {
    let mut m = QsoManager::new(QsoManagerConfig {
        our_callsign: "K5ARH".into(),
        our_grid: Some("EM12".into()),
        ..Default::default()
    });
    m.set_dial_frequency_source(Arc::new(AtomicU64::new(14_074_000)));
    m
}
fn marked(text: &str) -> bool {
    text.to_ascii_uppercase()
        .contains("<APP_PANCETTA_AUTO:4>TRUE")
}
async fn logged(metadata: &QsoMetadata) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("qsos.adi");
    let writer = AdifLogWriter::open(&path).await.unwrap();
    writer.append(metadata).await.unwrap();
    std::fs::read_to_string(path).unwrap()
}
async fn finish_cq(m: &QsoManager, manual: bool) -> QsoMetadata {
    let mut rx = m.subscribe();
    if manual {
        m.start_cq_manual(1500.0, None, false, None, None)
            .await
            .unwrap();
    } else {
        m.start_cq(1500.0, None, false, None).await.unwrap();
    }
    for (kind, raw) in [
        (
            MessageType::CqResponse {
                calling_station: "K5ARH".into(),
                responding_station: "DL1ABC".into(),
                grid: Some("JO62".into()),
            },
            "K5ARH DL1ABC JO62",
        ),
        (
            MessageType::ReportAck {
                to_station: "K5ARH".into(),
                from_station: "DL1ABC".into(),
                report: -12,
            },
            "K5ARH DL1ABC R-12",
        ),
        (
            MessageType::SeventyThree {
                to_station: "K5ARH".into(),
                from_station: "DL1ABC".into(),
            },
            "K5ARH DL1ABC 73",
        ),
    ] {
        m.process_message(kind, raw.into(), 1500.0, Some(-10.0))
            .await
            .unwrap();
    }
    let mut completed = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let QsoEvent::QsoCompleted { metadata, .. } = event {
            completed.push(metadata);
        }
    }
    assert_eq!(completed.len(), 1, "exactly one QsoCompleted");
    completed.pop().unwrap()
}
#[tokio::test]
async fn pan576_autonomous_cq_is_logged_marked() {
    let metadata = finish_cq(&manager(), false).await;
    assert_eq!(metadata.initiated_by, CallInitiation::Auto);
    assert!(marked(&logged(&metadata).await));
}
#[tokio::test]
async fn pan576_autonomous_call_renders_marked() {
    let m = manager();
    let id = m
        .respond_to_cq("DL1ABC".into(), 1500.0, Some(SlotParity::Even))
        .await
        .unwrap();
    let metadata = &m.get_qso(id).await.unwrap().metadata;
    assert!(marked(
        &AdifProcessor::new()
            .generate_record(&AdifProcessor::new().qso_to_adif(metadata, None))
            .unwrap()
    ));
}
#[tokio::test]
async fn pan576_operator_contacts_are_logged_unmarked() {
    let metadata = finish_cq(&manager(), true).await;
    assert_eq!(metadata.initiated_by, CallInitiation::Manual);
    assert!(!logged(&metadata)
        .await
        .to_ascii_uppercase()
        .contains("APP_PANCETTA_AUTO"));
    let m = manager();
    let id = m
        .respond_to_cq_manual("DL1ABC".into(), 1500.0, Some(SlotParity::Even))
        .await
        .unwrap();
    let qso = m.get_qso(id).await.unwrap();
    let metadata = &qso.metadata;
    let processor = AdifProcessor::new();
    let record = processor
        .generate_record(&processor.qso_to_adif(metadata, None))
        .unwrap();
    assert!(!record.to_ascii_uppercase().contains("APP_PANCETTA_AUTO"));
    let m = manager();
    let id = m
        .engage_hound("DL1ABC", 1500.0, None, Some(SlotParity::Even))
        .await
        .unwrap();
    let qso = m.get_qso(id).await.unwrap();
    let metadata = &qso.metadata;
    let processor = AdifProcessor::new();
    let record = processor
        .generate_record(&processor.qso_to_adif(metadata, None))
        .unwrap();
    assert!(!record.to_ascii_uppercase().contains("APP_PANCETTA_AUTO"));
    let m = manager();
    let mut rx = m.subscribe();
    let (id, outcome) = m
        .respond_to_caller_with_outcome(
            "DL1ABC".into(),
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
    let result = m
        .confirm_completion_aired(
            id,
            outcome.attempt_id(),
            "",
            &UnsentAttemptPayload {
                frequency_hz: 1500.0,
                remote_binding: None,
            },
            UtcTimestamp::now(),
        )
        .await;
    assert_eq!(result, CompletionAired::Committed);
    while let Ok(event) = rx.try_recv() {
        if let QsoEvent::QsoCompleted { metadata, .. } = event {
            assert!(!logged(&metadata)
                .await
                .to_ascii_uppercase()
                .contains("APP_PANCETTA_AUTO"));
            return;
        }
    }
    panic!("missing completion")
}
#[tokio::test]
async fn pan576_automatic_answer_is_logged_marked() {
    let m = manager();
    let mut rx = m.subscribe();
    let id = m
        .respond_to_caller_automatically(
            "DL1ABC".into(),
            1500.0,
            Some(SlotParity::Even),
            ResponseStep::SeventyThree,
            Some(-8.0),
            Some(-4),
            None,
        )
        .await
        .unwrap();
    let mut attempt = None;
    while let Ok(event) = rx.try_recv() {
        if let QsoEvent::MessageToSend { attempt_id, .. } = event {
            attempt = attempt_id;
        }
    }
    let result = m
        .confirm_completion_aired(
            id,
            attempt,
            "",
            &UnsentAttemptPayload {
                frequency_hz: 1500.0,
                remote_binding: None,
            },
            UtcTimestamp::now(),
        )
        .await;
    assert_eq!(result, CompletionAired::Committed);
    while let Ok(event) = rx.try_recv() {
        if let QsoEvent::QsoCompleted { metadata, .. } = event {
            assert_eq!(metadata.initiated_by, CallInitiation::Manual);
            assert!(marked(&logged(&metadata).await));
            return;
        }
    }
    panic!("missing completion")
}
async fn rebuild(mark: bool) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("qsos.adi");
    let output = dir.path().join("export.adi");
    let suffix = if mark {
        "<APP_PANCETTA_AUTO:4>true"
    } else {
        ""
    };
    std::fs::write(&source, format!("<ADIF_VER:5>3.1.4<EOH>\n<CALL:6>DL1ABC<QSO_DATE:8>20261201<TIME_ON:6>120000<FREQ:6>14.074<MODE:3>FT8{suffix}<EOR>\n")).unwrap();
    let db = QsoDatabase::replay_from_adif(dir.path().join("qso.db"), &source)
        .await
        .unwrap();
    db.export_to_adif(&output).await.unwrap();
    let db_record = std::fs::read_to_string(output).unwrap();
    if mark {
        assert!(marked(&db_record));
    } else {
        assert!(!db_record.to_ascii_uppercase().contains("APP_PANCETTA_AUTO"));
    }
    let p = AdifProcessor::new();
    let parsed = p.parse_bytes(&std::fs::read(source).unwrap());
    let plan = pancetta_qso::adif_export::plan_export(&p, &parsed, &Default::default());
    assert_eq!(plan.records.len(), 1);
    let exported = p.render_record(&plan.records[0]).unwrap();
    if mark {
        assert!(marked(&exported));
    } else {
        assert!(!exported.to_ascii_uppercase().contains("APP_PANCETTA_AUTO"));
    }
}
#[tokio::test]
async fn pan576_mark_survives_rebuild_and_export() {
    rebuild(true).await;
}
#[tokio::test]
async fn pan576_unmarked_record_stays_unmarked_after_rebuild_and_export() {
    rebuild(false).await;
}
