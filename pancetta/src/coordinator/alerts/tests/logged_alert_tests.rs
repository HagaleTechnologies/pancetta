//! PAN-563: logged-contact alerts. Each `ContactLogged` raises one alert per
//! target whose `on_logged` is set, once per contact (its QSO id), never
//! naming the QSO id in a payload.
use super::*;
use crate::message_bus::ContactLogged;
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

fn contact(qso_uuid: &str, band: Option<&str>, rst: Option<(i8, i8)>) -> ContactLogged {
    ContactLogged {
        qso_uuid: qso_uuid.into(),
        callsign: "DL1ABC".into(),
        band: band.map(Into::into),
        mode: "FT8".into(),
        rst_sent: rst.map(|(sent, _)| sent),
        rst_received: rst.map(|(_, received)| received),
        logged_at: UtcTimestamp::now(),
    }
}

fn build(config: AlertsConfig, tui: bool) -> AlertDispatcher {
    AlertDispatcher::new(
        config,
        CachedStationLookup::new(),
        Default::default(),
        tui,
        "K5TEST",
    )
    .unwrap()
}

async fn server_answering(status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    server
}

async fn complete(tasks: Vec<tokio::task::JoinHandle<()>>) {
    for task in tasks {
        task.await.unwrap();
    }
}

fn all_targets(server: &MockServer) -> AlertsConfig {
    let mut config = AlertsConfig::default();
    config.bell.enabled = true;
    config.ntfy.enabled = true;
    config.ntfy.server = server.uri();
    config.ntfy.topic = "k5test-shack".into();
    config.webhook.enabled = true;
    config.webhook.allow_private_targets = true;
    config.webhook.url = format!("{}/hook", server.uri());
    config
}

#[tokio::test]
async fn webhook_qso_logged_alert_names_call_band_mode_once_per_contact() {
    let server = server_answering(204).await;
    let mut config = AlertsConfig::default();
    config.webhook.enabled = true;
    config.webhook.allow_private_targets = true;
    config.webhook.url = format!("{}/hook", server.uri());
    config.webhook.on_logged = true;
    let mut d = build(config, false);
    let first_id = uuid::Uuid::new_v4().to_string();
    let first = contact(&first_id, Some("20m"), Some((-12, -10)));

    let (bell, tasks) = d.on_logged(&first);
    assert!(!bell);
    assert_eq!(tasks.len(), 1);
    complete(tasks).await;
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    let body: Value = received[0].body_json().unwrap();
    assert_eq!(body["type"], "qso_logged_alert");
    assert_eq!(body["source"], "pancetta");
    assert_eq!(body["version"], 1);
    assert_eq!(body["callsign"], "DL1ABC");
    assert_eq!(body["band"], "20m");
    assert_eq!(body["mode"], "FT8");
    assert_eq!(body["rst_sent"], -12);
    assert_eq!(body["rst_received"], -10);
    assert!(body["entity"].as_str().unwrap().contains("Germany"));
    let text = String::from_utf8(received[0].body.clone()).unwrap();
    assert!(
        !text.contains(&first_id),
        "the QSO id never leaves pancetta"
    );

    assert!(
        d.on_logged(&first).1.is_empty(),
        "the same contact alerts once"
    );
    let second = contact(
        &uuid::Uuid::new_v4().to_string(),
        Some("20m"),
        Some((-5, -9)),
    );
    let tasks = d.on_logged(&second).1;
    assert_eq!(
        tasks.len(),
        1,
        "a second contact with the same station alerts"
    );
    complete(tasks).await;
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn ntfy_logged_alert_text_and_unknown_band() {
    let server = server_answering(200).await;
    let mut config = AlertsConfig::default();
    config.ntfy.enabled = true;
    config.ntfy.server = server.uri();
    config.ntfy.topic = "k5test-shack".into();
    config.ntfy.on_logged = true;
    let mut d = build(config, false);
    complete(
        d.on_logged(&contact("qso-a", Some("20m"), Some((-12, -10))))
            .1,
    )
    .await;
    complete(d.on_logged(&contact("qso-b", None, None)).1).await;
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);
    let first: Value = received[0].body_json().unwrap();
    assert_eq!(first["topic"], "k5test-shack");
    assert_eq!(first["title"], "QSO logged: DL1ABC");
    assert_eq!(
        first["message"],
        "QSO with DL1ABC (Fed. Rep. of Germany) logged on 20m FT8 (RST -12/-10)"
    );
    let second: Value = received[1].body_json().unwrap();
    assert_eq!(
        second["message"],
        "QSO with DL1ABC (Fed. Rep. of Germany) logged on unknown band FT8 (RST --/--)"
    );

    let hook = server_answering(204).await;
    let mut config = AlertsConfig::default();
    config.webhook.enabled = true;
    config.webhook.allow_private_targets = true;
    config.webhook.url = format!("{}/hook", hook.uri());
    config.webhook.on_logged = true;
    let mut d = build(config, false);
    complete(d.on_logged(&contact("qso-b", None, None)).1).await;
    let body: Value = hook.received_requests().await.unwrap()[0]
        .body_json()
        .unwrap();
    assert_eq!(body["band"], "unknown");
    assert!(body["rst_sent"].is_null() && body["rst_received"].is_null());
}

#[tokio::test]
async fn each_target_on_logged_is_independent() {
    for target in 0..3 {
        let server = server_answering(200).await;
        let mut config = all_targets(&server);
        match target {
            0 => config.bell.on_logged = true,
            1 => config.ntfy.on_logged = true,
            _ => config.webhook.on_logged = true,
        }
        let mut d = build(config.clone(), true);
        let (bell, tasks) = d.on_logged(&contact("qso-1", Some("20m"), Some((-12, -10))));
        assert_eq!(bell, target == 0, "target {target}");
        assert_eq!(tasks.len(), usize::from(target > 0), "target {target}");
        complete(tasks).await;
        let received = server.received_requests().await.unwrap();
        match target {
            0 => assert!(received.is_empty()),
            1 => {
                assert_eq!(received.len(), 1);
                assert_eq!(received[0].url.path(), "/");
            }
            _ => {
                assert_eq!(received.len(), 1);
                assert_eq!(received[0].url.path(), "/hook");
                let body: Value = received[0].body_json().unwrap();
                assert_eq!(body["type"], "qso_logged_alert");
            }
        }
        if target == 0 {
            // The bell never rings without a TUI attached.
            assert!(
                !build(config, false)
                    .on_logged(&contact("qso-2", Some("20m"), None))
                    .0
            );
        }
    }
}
