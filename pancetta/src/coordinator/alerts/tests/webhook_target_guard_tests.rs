// PAN-361. `AlertDispatcher::new` re-checks the webhook target, so a config
// that reached the station without validation never posts to a loopback,
// private or plaintext target unless `allow_private_targets` is set.
use super::*;
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

fn pinned_decode(call: &str) -> pancetta_ft8::DecodedMessage {
    let mut msg = pancetta_ft8::DecodedMessage::new(
        pancetta_ft8::Ft8Message {
            from_callsign: Some(call.into()),
            grid_square: Some("FN42".into()),
            ..Default::default()
        },
        -8.0,
        1.0,
        1500.0,
        0.0,
    );
    msg.text = format!("K1ABC {call} -08");
    msg.captured_dial_hz = Some(14_074_000);
    msg
}

#[tokio::test]
async fn dispatcher_turns_off_a_private_webhook_without_the_opt_in() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let mut config = AlertsConfig::default();
    config.webhook.enabled = true;
    config.webhook.url = format!("{}/hook", server.uri());
    assert!(server.uri().starts_with("http://127.0.0.1"));
    assert!(config.webhook.restricted_target().is_some());

    let mut refused = AlertDispatcher::new(
        config.clone(),
        CachedStationLookup::new(),
        Default::default(),
        false,
        "",
    )
    .expect("a refused webhook target turns the channel off, never fails new()");
    assert!(!refused.config.webhook.enabled);
    let (bell, tasks) = refused.on_decode(&pinned_decode("VP8ABC"), 14_074_000, &["VP8ABC".into()]);
    assert!(!bell);
    assert!(tasks.is_empty(), "no webhook task without the opt-in");
    assert!(refused
        .flush_due(Instant::now() + Duration::from_secs(61))
        .is_none());
    assert!(server.received_requests().await.unwrap().is_empty());

    config.webhook.allow_private_targets = true;
    let mut allowed = AlertDispatcher::new(
        config,
        CachedStationLookup::new(),
        Default::default(),
        false,
        "",
    )
    .unwrap();
    let (_, tasks) = allowed.on_decode(&pinned_decode("VP8ABC"), 14_074_000, &["VP8ABC".into()]);
    assert_eq!(tasks.len(), 1);
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
}

/// PAN-563: the PAN-361 guard covers called-me and logged-contact alerts.
#[tokio::test]
async fn called_and_logged_alerts_never_post_to_a_refused_target() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;
    let mut config = AlertsConfig::default();
    config.webhook.enabled = true;
    config.webhook.on_called = true;
    config.webhook.on_logged = true;
    config.webhook.url = format!("{}/hook", server.uri());
    let mut called = pancetta_ft8::DecodedMessage::new(
        pancetta_ft8::Ft8Message::from_text("K5TEST DL1ABC JO31"),
        -8.0,
        1.0,
        1500.0,
        0.0,
    );
    called.text = "K5TEST DL1ABC JO31".into();
    called.captured_dial_hz = Some(14_074_000);
    let logged = |qso_uuid: &str| crate::message_bus::ContactLogged {
        qso_uuid: qso_uuid.into(),
        callsign: "DL1ABC".into(),
        band: Some("20m".into()),
        mode: "FT8".into(),
        rst_sent: Some(-12),
        rst_received: Some(-10),
        logged_at: UtcTimestamp::now(),
    };

    let mut refused = AlertDispatcher::new(
        config.clone(),
        CachedStationLookup::new(),
        Default::default(),
        false,
        "K5TEST",
    )
    .unwrap();
    assert!(!refused.config.webhook.enabled);
    assert!(refused.on_decode(&called, 14_074_000, &[]).1.is_empty());
    assert!(refused.on_logged(&logged("qso-1")).1.is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());

    config.webhook.allow_private_targets = true;
    let mut allowed = AlertDispatcher::new(
        config,
        CachedStationLookup::new(),
        Default::default(),
        false,
        "K5TEST",
    )
    .unwrap();
    let mut tasks = allowed.on_decode(&called, 14_074_000, &[]).1;
    assert_eq!(tasks.len(), 1);
    let logged_tasks = allowed.on_logged(&logged("qso-1")).1;
    assert_eq!(logged_tasks.len(), 1);
    tasks.extend(logged_tasks);
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}
