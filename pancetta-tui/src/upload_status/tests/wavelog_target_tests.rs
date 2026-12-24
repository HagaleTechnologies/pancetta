//! PAN-570: Wavelog is target `W`, sorted after LoTW; the five existing
//! targets keep their letters, labels and order.
use super::*;

#[test]
fn pan570_wavelog_target_letter_label_and_order() {
    let existing = [
        (UploadTarget::Qrz, 'Q', "QRZ Logbook"),
        (UploadTarget::ClubLog, 'C', "ClubLog"),
        (UploadTarget::Eqsl, 'E', "eQSL"),
        (UploadTarget::Cqdx, 'D', "cqdx.io"),
        (UploadTarget::Lotw, 'L', "LoTW"),
    ];
    for (target, letter, label) in existing {
        assert_eq!(target.letter(), letter);
        assert_eq!(target.label(), label);
    }
    let mut order: Vec<UploadTarget> = existing.iter().map(|(t, _, _)| *t).collect();
    let canonical = order.clone();
    order.sort();
    assert_eq!(order, canonical, "the existing display order is unchanged");

    assert_eq!(UploadTarget::Wavelog.letter(), 'W');
    assert_eq!(UploadTarget::Wavelog.label(), "Wavelog");
    for (target, _, _) in existing {
        assert!(
            target < UploadTarget::Wavelog,
            "{target:?} sorts before Wavelog"
        );
        assert_ne!(target.letter(), 'W');
    }

    let status = QsoUploadStatus {
        uuid: "u-570".into(),
        callsign: "DL1ABC".into(),
        revision: 1,
        targets: vec![
            (
                UploadTarget::Lotw,
                TargetUploadStatus::new(UploadState::Accepted, "accepted"),
            ),
            (
                UploadTarget::Wavelog,
                TargetUploadStatus::new(UploadState::Accepted, "accepted"),
            ),
        ],
    };
    assert_eq!(glyph_cells(&status), "L\u{2713} W\u{2713}");
    assert_eq!(
        status.state(UploadTarget::Wavelog),
        Some(UploadState::Accepted)
    );
}
