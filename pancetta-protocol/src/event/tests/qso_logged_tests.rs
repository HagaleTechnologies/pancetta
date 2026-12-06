use super::*;
use crate::ServerFrame;
use pancetta_core::time::UtcTimestamp;
use std::collections::BTreeSet;

fn sample(state: QsoLoggedState, remote_id: Option<&str>) -> ServerEvent {
    ServerEvent::QsoLogged {
        qso_id: "5d0c6c3e-7b1a-4c55-9a0e-2f4f3b1d9e10".into(),
        destination: "cqdx".into(),
        state,
        remote_id: remote_id.map(str::to_owned),
        at: UtcTimestamp::from_ymd_hms(2026, 12, 6, 15, 2, 1).unwrap(),
    }
}

#[test]
fn qso_logged_has_exactly_the_v1_5_member_keys() {
    let expected: BTreeSet<_> = ["event", "qsoId", "destination", "state", "remoteId", "at"].into();
    for state in [
        QsoLoggedState::Queued,
        QsoLoggedState::Uploaded,
        QsoLoggedState::Duplicate,
        QsoLoggedState::Held,
    ] {
        let value = serde_json::to_value(sample(state, None)).unwrap();
        let keys: BTreeSet<_> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, expected);
        assert_eq!(value["event"], "qsoLogged");
        let at = value["at"].as_str().unwrap();
        assert!(at.ends_with('Z'));
        assert!(at.parse::<UtcTimestamp>().is_ok());
    }
}

#[test]
fn qso_logged_state_wire_values() {
    for (state, expected) in [
        (QsoLoggedState::Queued, "queued"),
        (QsoLoggedState::Uploaded, "uploaded"),
        (QsoLoggedState::Duplicate, "duplicate"),
        (QsoLoggedState::Held, "held"),
    ] {
        assert_eq!(serde_json::to_value(state).unwrap(), expected);
        assert_eq!(
            serde_json::from_str::<QsoLoggedState>(&format!("\"{expected}\"")).unwrap(),
            state
        );
    }
}

#[test]
fn qso_logged_remote_id_is_null_or_string_and_absent_reads_none() {
    let null = serde_json::to_value(sample(QsoLoggedState::Queued, None)).unwrap();
    assert!(null["remoteId"].is_null());
    let some = serde_json::to_value(sample(QsoLoggedState::Uploaded, Some("qso-8842"))).unwrap();
    assert_eq!(some["remoteId"], "qso-8842");
    let mut absent = null;
    absent.as_object_mut().unwrap().remove("remoteId");
    assert!(matches!(
        serde_json::from_value::<ServerEvent>(absent).unwrap(),
        ServerEvent::QsoLogged {
            remote_id: None,
            ..
        }
    ));
}

#[test]
fn qso_logged_frame_round_trips() {
    let event = sample(QsoLoggedState::Uploaded, Some("qso-8842"));
    let frame = ServerFrame::event(event.clone());
    let value = serde_json::to_value(&frame).unwrap();
    assert_eq!(value["frame"], "event");
    assert_eq!(value["event"]["event"], "qsoLogged");
    assert_eq!(serde_json::from_value::<ServerFrame>(value).unwrap(), frame);
}
