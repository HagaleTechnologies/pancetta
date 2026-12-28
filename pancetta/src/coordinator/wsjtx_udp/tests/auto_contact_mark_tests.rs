use super::*;

#[tokio::test]
async fn pan576_logged_adif_carries_no_local_only_field() {
    let listener = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut config = pancetta_config::Config::default();
    config.network.wsjtx_udp.enabled = true;
    config.network.wsjtx_udp.destination = listener.local_addr().unwrap().to_string();
    let mut coordinator = super::replay_gate_tests::wsjtx_coordinator(config).await;
    let (tx, rx) = tokio::sync::broadcast::channel(4);
    coordinator.wsjtx_qso_events_rx = Some(rx);
    coordinator.start_wsjtx_udp_component().await.unwrap();
    let mut metadata = super::qso_logged_tests::metadata();
    metadata
        .tags
        .insert("APP_PANCETTA_AUTO".into(), "true".into());
    tx.send(pancetta_qso::QsoEvent::QsoCompleted {
        qso_id: metadata.qso_id,
        metadata,
        state_history: vec![],
        messages: vec![],
    })
    .unwrap();
    let text = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        let mut buffer = [0; 8192];
        loop {
            let (n, _) = listener.recv_from(&mut buffer).await.unwrap();
            let text = String::from_utf8_lossy(&buffer[..n]).into_owned();
            if text.contains("<programid:8>pancetta") {
                break text;
            }
        }
    })
    .await
    .unwrap();
    assert!(!text.to_ascii_uppercase().contains("APP_PANCETTA_AUTO"));
    coordinator
        .shutdown_signal
        .store(true, std::sync::atomic::Ordering::Release);
}
