//! PAN-570: a queue file written before Wavelog existed still opens, and a
//! Wavelog entry added to it round-trips.
use super::*;
use pancetta_core::time::UtcTimestamp;

/// A schema-1 queue file written by the previous version (research probe 5):
/// four entries naming four of the five old destinations, one held, and one
/// cqdx receipt naming the fifth.
const PREVIOUS_VERSION_FILE: &str = r#"{
  "schema_version": 1,
  "entries": [
    {
      "id": "91e5129f-f444-4b8c-88d5-a859758ee862",
      "qso_id": "11111111-1111-4111-8111-111111111111",
      "destination": "clublog",
      "call": "DL1ABC",
      "payload": "<CALL:6>DL1ABC<EOR>",
      "enqueued_at": "2025-12-22T10:40:00Z",
      "attempts": 0,
      "last_attempt_at": null,
      "last_error": null,
      "state": "pending"
    },
    {
      "id": "ddcb29f0-15af-4be9-beb0-d73ba81ec059",
      "qso_id": "11111111-1111-4111-8111-111111111111",
      "destination": "qrz_logbook",
      "call": "DL1ABC",
      "payload": "<CALL:6>DL1ABC<EOR>",
      "enqueued_at": "2025-12-22T10:40:00Z",
      "attempts": 0,
      "last_attempt_at": null,
      "last_error": null,
      "state": "pending"
    },
    {
      "id": "0caf5026-ba7c-46ef-9066-44aad85d59e4",
      "qso_id": "11111111-1111-4111-8111-111111111111",
      "destination": "eqsl",
      "call": "DL1ABC",
      "payload": "<CALL:6>DL1ABC<EOR>",
      "enqueued_at": "2025-12-22T10:40:00Z",
      "attempts": 1,
      "last_attempt_at": "2025-12-22T10:40:00Z",
      "last_error": "eQSL upload failed: HTTP 400 Bad Request — bad record",
      "state": "held"
    },
    {
      "id": "2b02ef17-8047-4113-9dcc-b29e0a0cca9b",
      "qso_id": "11111111-1111-4111-8111-111111111111",
      "destination": "lotw",
      "call": "DL1ABC",
      "payload": "<CALL:6>DL1ABC<EOR>",
      "enqueued_at": "2025-12-22T10:40:00Z",
      "attempts": 0,
      "last_attempt_at": null,
      "last_error": null,
      "state": "pending"
    }
  ],
  "accepted": [
    {
      "qso_id": "11111111-1111-4111-8111-111111111111",
      "destination": "cqdx",
      "remote_id": "abc123",
      "accepted_at": "2025-12-22T10:40:00Z"
    }
  ]
}"#;

#[test]
fn pan570_previous_version_queue_file_opens_and_gains_wavelog() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OUTBOX_FILE_NAME);
    std::fs::write(&path, PREVIOUS_VERSION_FILE).unwrap();

    let (mut store, quarantine) = OutboxStore::open(path.clone());
    assert!(quarantine.is_none(), "old file quarantined: {quarantine:?}");
    assert!(path.exists(), "the old file must stay in place");
    let qso_id: Uuid = "11111111-1111-4111-8111-111111111111".parse().unwrap();

    let destinations: Vec<UploadDestination> =
        store.entries().iter().map(|e| e.destination).collect();
    assert_eq!(
        destinations,
        vec![
            UploadDestination::ClubLog,
            UploadDestination::QrzLogbook,
            UploadDestination::Eqsl,
            UploadDestination::Lotw,
        ]
    );
    let held = &store.entries()[2];
    assert_eq!(held.state, EntryState::Held);
    assert_eq!(held.attempts, 1);
    assert_eq!(
        held.last_error.as_deref(),
        Some("eQSL upload failed: HTTP 400 Bad Request — bad record")
    );
    assert!(store
        .entries()
        .iter()
        .all(|e| e.call == "DL1ABC" && e.payload == "<CALL:6>DL1ABC<EOR>"));
    assert_eq!(
        store
            .accepted_receipt(qso_id, UploadDestination::Cqdx)
            .map(|r| r.remote_id.as_str()),
        Some("abc123")
    );

    let added = store.add(
        vec![NewUpload {
            qso_id,
            destination: UploadDestination::Wavelog,
            call: "DL1ABC".into(),
            payload: "<CALL:6>DL1ABC<EOR>".into(),
        }],
        UtcTimestamp::now(),
    );
    assert_eq!(added.added, 1);
    OutboxStore::write_atomic(&path, &store.to_bytes().unwrap()).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(
        written.contains("\"destination\": \"wavelog\"")
            || written.contains("\"destination\":\"wavelog\"")
    );

    let (again, quarantine) = OutboxStore::open(path);
    assert!(quarantine.is_none());
    assert_eq!(again.entries(), store.entries());
    assert_eq!(again.entries()[4].destination, UploadDestination::Wavelog);
    assert_eq!(again.entries()[2].state, EntryState::Held);
    assert_eq!(
        again
            .accepted_receipt(qso_id, UploadDestination::Cqdx)
            .map(|r| r.remote_id.as_str()),
        Some("abc123")
    );
}

#[test]
fn pan570_wavelog_label_and_config_section() {
    assert_eq!(UploadDestination::Wavelog.label(), "Wavelog");
    assert_eq!(
        UploadDestination::Wavelog.config_section(),
        "[network.wavelog]"
    );
    assert_eq!(UploadDestination::ALL.len(), 6);
    assert_eq!(UploadDestination::ALL[5], UploadDestination::Wavelog);
    assert_eq!(
        &UploadDestination::ALL[..5],
        &[
            UploadDestination::ClubLog,
            UploadDestination::QrzLogbook,
            UploadDestination::Eqsl,
            UploadDestination::Cqdx,
            UploadDestination::Lotw,
        ]
    );
    assert_eq!(
        serde_json::to_string(&UploadDestination::Wavelog).unwrap(),
        "\"wavelog\""
    );
}
