//! Upload-worker qsoLogged transitions use the real outbox and display bus.
use super::tests::{
    login, ok, record_rejected, start_logged, transient, upload, wait_until, FakeTransport, TIMING,
};
use super::*;
use pancetta_dx::upload_outbox::UploadDestination::{ClubLog, Cqdx, Eqsl, QrzLogbook};
use pancetta_protocol::QsoLoggedState;

async fn setup(
    transport: FakeTransport,
) -> (
    super::tests::Rig,
    crossbeam_channel::Receiver<crate::message_bus::ComponentMessage>,
) {
    let bus = MessageBus::new(128).unwrap();
    let (_, rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    let relay = QsoLoggedRelay::new(bus, Arc::new(AtomicBool::new(true)));
    (
        start_logged(tempfile::tempdir().unwrap(), transport, relay),
        rx,
    )
}

async fn next_state(
    rx: &crossbeam_channel::Receiver<crate::message_bus::ComponentMessage>,
) -> (String, UploadDestination, QsoLoggedState, Option<String>) {
    let rx = rx.clone();
    let msg = tokio::task::spawn_blocking(move || rx.recv_timeout(Duration::from_secs(2)))
        .await
        .unwrap()
        .unwrap();
    match msg.message_type {
        crate::message_bus::MessageType::QsoUploadState {
            qso_id,
            destination,
            state,
            remote_id,
            ..
        } => (qso_id, destination, state, remote_id),
        other => panic!("unexpected bus message: {other:?}"),
    }
}

#[tokio::test]
async fn accepted_upload_sends_uploaded_with_remote_id() {
    let transport = FakeTransport::new(&[Cqdx]).always(
        Cqdx,
        Delivery::Accepted {
            duplicate: false,
            remote_id: Some("qso-8842".into()),
        },
    );
    let (rig, rx) = setup(transport).await;
    let item = upload(Cqdx, "K1ABC");
    let id = item.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![item]).await);
    assert_eq!(
        next_state(&rx).await,
        (id, Cqdx, QsoLoggedState::Uploaded, Some("qso-8842".into()))
    );
}

#[tokio::test]
async fn duplicate_sends_duplicate() {
    let (rig, rx) = setup(FakeTransport::new(&[Cqdx]).always(
        Cqdx,
        Delivery::Accepted {
            duplicate: true,
            remote_id: None,
        },
    ))
    .await;
    let item = upload(Cqdx, "K1ABC");
    let id = item.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![item]).await);
    assert_eq!(
        next_state(&rx).await,
        (id, Cqdx, QsoLoggedState::Duplicate, None)
    );
}

#[tokio::test]
async fn transient_failure_sends_queued() {
    let (rig, rx) = setup(FakeTransport::new(&[ClubLog]).always(ClubLog, transient())).await;
    let item = upload(ClubLog, "K1ABC");
    let id = item.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![item]).await);
    assert_eq!(
        next_state(&rx).await,
        (id, ClubLog, QsoLoggedState::Queued, None)
    );
}

#[tokio::test]
async fn record_rejection_sends_held() {
    let (rig, rx) = setup(FakeTransport::new(&[Eqsl]).always(Eqsl, record_rejected())).await;
    let item = upload(Eqsl, "K1ABC");
    let id = item.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![item]).await);
    assert_eq!(
        next_state(&rx).await,
        (id, Eqsl, QsoLoggedState::Held, None)
    );
}

#[tokio::test]
async fn login_rejection_sends_held_for_every_pending_entry_of_that_destination() {
    let (rig, rx) = setup(FakeTransport::new(&[QrzLogbook]).always(QrzLogbook, login())).await;
    let a = upload(QrzLogbook, "A1A");
    let b = upload(QrzLogbook, "B1B");
    let ids = [a.qso_id.to_string(), b.qso_id.to_string()];
    assert!(rig.handle.enqueue(vec![a, b]).await);
    let first = next_state(&rx).await;
    let second = next_state(&rx).await;
    assert!(ids.contains(&first.0) && ids.contains(&second.0) && first.0 != second.0);
    assert_eq!(first.2, QsoLoggedState::Held);
    assert_eq!(second.2, QsoLoggedState::Held);
}

#[tokio::test]
async fn full_queue_sends_held() {
    let bus = MessageBus::new(16).unwrap();
    let (_, rx) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    let relay = QsoLoggedRelay::new(bus, Arc::new(AtomicBool::new(true)));
    let rig = super::tests::start_logged_with_capacity(
        tempfile::tempdir().unwrap(),
        0,
        FakeTransport::new(&[ClubLog]),
        relay,
    );
    let item = upload(ClubLog, "K1ABC");
    let id = item.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![item]).await);
    assert_eq!(
        next_state(&rx).await,
        (id, ClubLog, QsoLoggedState::Held, None)
    );
}

#[tokio::test]
async fn batch_for_a_login_rejected_destination_sends_held() {
    let (rig, rx) = setup(FakeTransport::new(&[QrzLogbook]).always(QrzLogbook, login())).await;
    let first = upload(QrzLogbook, "A1A");
    assert!(rig.handle.enqueue(vec![first]).await);
    let _ = next_state(&rx).await;
    let second = upload(QrzLogbook, "B1B");
    let id = second.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![second]).await);
    assert_eq!(
        next_state(&rx).await,
        (id, QrzLogbook, QsoLoggedState::Held, None)
    );
}

#[tokio::test]
async fn repeated_transient_failures_send_one_queued() {
    let (rig, rx) = setup(FakeTransport::new(&[ClubLog]).always(ClubLog, transient())).await;
    assert!(rig.handle.enqueue(vec![upload(ClubLog, "K1ABC")]).await);
    assert_eq!(next_state(&rx).await.2, QsoLoggedState::Queued);
    wait_until(|| rig.transport.calls_to(ClubLog) >= 3).await;
    tokio::time::sleep(TIMING.tick * 2).await;
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn held_upload_is_retried_only_after_restart_then_sends_uploaded() {
    let (rig, rx) = setup(FakeTransport::new(&[Eqsl]).always(Eqsl, record_rejected())).await;
    let item = upload(Eqsl, "K1ABC");
    let id = item.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![item]).await);
    assert_eq!(next_state(&rx).await.2, QsoLoggedState::Held);
    tokio::time::sleep(TIMING.tick * 10).await;
    assert_eq!(rig.transport.calls_to(Eqsl), 1);
    rig.shutdown.store(true, Ordering::Release);
    let super::tests::Rig {
        _dir: dir,
        handle,
        task,
        ..
    } = rig;
    stop_upload_outbox(Some(handle), Some(task), TIMING).await;
    let bus = MessageBus::new(16).unwrap();
    let (_, rx2) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    let relay = QsoLoggedRelay::new(bus, Arc::new(AtomicBool::new(true)));
    let rig2 = start_logged(dir, FakeTransport::new(&[Eqsl]).always(Eqsl, ok()), relay);
    assert_eq!(
        next_state(&rx2).await,
        (id, Eqsl, QsoLoggedState::Uploaded, None)
    );
    assert_eq!(rig2.transport.calls_to(Eqsl), 1);
}

#[tokio::test]
async fn login_held_destination_is_retried_only_after_restart() {
    let (rig, rx) = setup(FakeTransport::new(&[QrzLogbook]).always(QrzLogbook, login())).await;
    let item = upload(QrzLogbook, "K1ABC");
    let id = item.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![item]).await);
    assert_eq!(next_state(&rx).await.2, QsoLoggedState::Held);
    tokio::time::sleep(TIMING.tick * 10).await;
    assert_eq!(rig.transport.calls_to(QrzLogbook), 1);
    rig.shutdown.store(true, Ordering::Release);
    let super::tests::Rig {
        _dir: dir,
        handle,
        task,
        ..
    } = rig;
    stop_upload_outbox(Some(handle), Some(task), TIMING).await;
    let bus = MessageBus::new(16).unwrap();
    let (_, rx2) = bus
        .create_channel(ComponentId::RemoteGateway)
        .await
        .unwrap();
    let relay = QsoLoggedRelay::new(bus, Arc::new(AtomicBool::new(true)));
    let rig2 = start_logged(
        dir,
        FakeTransport::new(&[QrzLogbook]).always(QrzLogbook, ok()),
        relay,
    );
    assert_eq!(
        next_state(&rx2).await,
        (id, QrzLogbook, QsoLoggedState::Uploaded, None)
    );
    assert_eq!(rig2.transport.calls_to(QrzLogbook), 1);
}

/// PAN-570: the worker delivers to Wavelog, but only the ClubLog delivery
/// becomes a `QsoUploadState` for the remote gateway; another repository
/// reads a fixed list of destination names.
#[tokio::test]
async fn pan570_wavelog_delivery_sends_no_qso_logged_frame() {
    use pancetta_dx::upload_outbox::UploadDestination::Wavelog;
    let (rig, rx) = setup(
        FakeTransport::new(&[ClubLog, Wavelog])
            .always(ClubLog, ok())
            .always(Wavelog, ok()),
    )
    .await;
    let wavelog = upload(Wavelog, "DL1ABC");
    let clublog = upload(ClubLog, "DL1ABC");
    let id = clublog.qso_id.to_string();
    assert!(rig.handle.enqueue(vec![wavelog, clublog]).await);
    wait_until(|| rig.transport.calls_to(Wavelog) == 1 && rig.transport.calls_to(ClubLog) == 1)
        .await;
    assert_eq!(
        next_state(&rx).await,
        (id, ClubLog, QsoLoggedState::Uploaded, None)
    );
    tokio::time::sleep(TIMING.tick * 4).await;
    assert!(
        rx.try_recv().is_err(),
        "no Wavelog state reaches the gateway"
    );
}
