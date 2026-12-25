//! PAN-563: called-me alerts. A decode addressed to `[station].callsign`,
//! decided by the shared `decode_directed_at_us` predicate on the typed
//! destination, alerts each target whose `on_called` is set, through the
//! dispatcher's dedupe, failure pause and webhook cap.
use super::*;
use crate::message_bus::ContactLogged;
use pancetta_ft8::{DecodedMessage, Ft8Message};
use wiremock::{
    matchers::{method, path},
    Mock, MockServer, ResponseTemplate,
};

const OUR: &str = "K5TEST";
const DIAL: u64 = 14_074_000;

/// A decode built from its text through the shared parser, heard on 20m at
/// 1500 Hz with SNR -8.
fn parsed(text: &str) -> DecodedMessage {
    let mut msg = DecodedMessage::new(Ft8Message::from_text(text), -8.0, 1.0, 1500.0, 0.0);
    msg.text = text.into();
    msg.captured_dial_hz = Some(DIAL);
    msg
}

/// "The test decode": `K5TEST DL1ABC JO31`.
fn test_decode() -> DecodedMessage {
    parsed("K5TEST DL1ABC JO31")
}

/// A decode with typed fields set directly, so its `text` can disagree with
/// its typed destination.
fn directed(to: Option<&str>, from: &str, text: &str) -> DecodedMessage {
    let mut msg = DecodedMessage::new(
        Ft8Message {
            from_callsign: Some(from.into()),
            to_callsign: to.map(Into::into),
            grid_square: Some("JO31".into()),
            ..Default::default()
        },
        -8.0,
        1.0,
        1500.0,
        0.0,
    );
    msg.text = text.into();
    msg.captured_dial_hz = Some(DIAL);
    msg
}

fn logged(qso_uuid: &str) -> ContactLogged {
    ContactLogged {
        qso_uuid: qso_uuid.into(),
        callsign: "DL1ABC".into(),
        band: Some("20m".into()),
        mode: "FT8".into(),
        rst_sent: Some(-12),
        rst_received: Some(-10),
        logged_at: UtcTimestamp::now(),
    }
}

fn build(config: AlertsConfig, tui: bool, our: &str) -> AlertDispatcher {
    AlertDispatcher::new(
        config,
        CachedStationLookup::new(),
        Default::default(),
        tui,
        our,
    )
    .unwrap()
}

fn bell_on_called() -> AlertsConfig {
    let mut config = AlertsConfig::default();
    config.bell.enabled = true;
    config.bell.on_called = true;
    config
}

fn ntfy_config(server: &MockServer) -> AlertsConfig {
    let mut config = AlertsConfig::default();
    config.ntfy.enabled = true;
    config.ntfy.server = server.uri();
    config.ntfy.topic = "k5test-shack".into();
    config
}

fn webhook_config(server: &MockServer) -> AlertsConfig {
    let mut config = AlertsConfig::default();
    config.webhook.enabled = true;
    config.webhook.allow_private_targets = true;
    config.webhook.url = format!("{}/hook", server.uri());
    config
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

async fn requests(server: &MockServer) -> Vec<wiremock::Request> {
    server.received_requests().await.unwrap()
}

fn backdate(d: &mut AlertDispatcher, by: Duration) {
    for seen in d.dedupe.values_mut() {
        *seen -= by;
    }
}

#[tokio::test]
async fn ntfy_called_me_alert_names_caller_band_and_snr() {
    let server = server_answering(200).await;
    let mut config = ntfy_config(&server);
    config.ntfy.on_called = true;
    let mut d = build(config, false, OUR);
    let (bell, tasks) = d.on_decode(&test_decode(), DIAL, &[]);
    assert!(!bell);
    assert_eq!(tasks.len(), 1);
    complete(tasks).await;
    let received = requests(&server).await;
    assert_eq!(received.len(), 1);
    assert_eq!(received[0].url.path(), "/");
    let body: Value = received[0].body_json().unwrap();
    assert_eq!(body["topic"], "k5test-shack");
    let title = body["title"].as_str().unwrap();
    assert!(title.contains("DL1ABC"), "{title}");
    let message = body["message"].as_str().unwrap();
    for part in ["DL1ABC", "20m", "SNR -8"] {
        assert!(message.contains(part), "{message} lacks {part}");
    }
}

#[tokio::test]
async fn repeat_call_within_dedupe_secs_sends_nothing() {
    let server = server_answering(200).await;
    let mut config = ntfy_config(&server);
    config.ntfy.on_called = true;
    let mut d = build(config, false, OUR);
    complete(d.on_decode(&test_decode(), DIAL, &[]).1).await;
    backdate(&mut d, Duration::from_secs(15));
    assert!(d.on_decode(&test_decode(), DIAL, &[]).1.is_empty());
    assert_eq!(requests(&server).await.len(), 1);
    backdate(&mut d, Duration::from_secs(301 - 15));
    let tasks = d.on_decode(&test_decode(), DIAL, &[]).1;
    assert_eq!(tasks.len(), 1);
    complete(tasks).await;
    assert_eq!(requests(&server).await.len(), 2);
}

#[test]
fn tier_and_called_alerts_dedupe_separately() {
    let pins = vec!["DL1ABC".to_string()];
    let pinned_cq = parsed("CQ DL1ABC JO31");

    let mut d = build(bell_on_called(), true, OUR);
    assert!(d.on_decode(&pinned_cq, DIAL, &pins).0, "pinned CQ rings");
    assert!(
        d.on_decode(&test_decode(), DIAL, &pins).0,
        "a pin alert must not hide a call to us"
    );

    let mut fresh = build(bell_on_called(), true, OUR);
    assert!(fresh.on_decode(&test_decode(), DIAL, &pins).0);
    assert!(
        fresh.on_decode(&pinned_cq, DIAL, &pins).0,
        "a called-me alert must not hide a later pin alert"
    );
}

#[test]
fn called_me_follows_the_shared_directed_predicate() {
    let rings = |decode: &DecodedMessage, our: &str, live: u64| {
        build(bell_on_called(), true, our)
            .on_decode(decode, live, &[])
            .0
    };
    for to in ["K5TEST", "k5test", "EA8/K5TEST", "K5TEST/P", "<K5TEST>"] {
        assert!(
            rings(
                &directed(Some(to), "DL1ABC", "K5TEST DL1ABC JO31"),
                OUR,
                DIAL
            ),
            "to {to} should alert"
        );
    }
    for text in ["K5TEST DL1ABC R-12", "K5TEST DL1ABC RR73"] {
        assert!(rings(&parsed(text), OUR, DIAL), "{text} should alert");
    }

    for to in ["<...>", "K5TES", ""] {
        assert!(
            !rings(
                &directed(Some(to), "DL1ABC", "K5TEST DL1ABC JO31"),
                OUR,
                DIAL
            ),
            "to {to:?} must not alert"
        );
    }
    assert!(!rings(
        &directed(None, "DL1ABC", "K5TEST DL1ABC JO31"),
        OUR,
        DIAL
    ));
    for text in [
        "CQ DL1ABC JO31",
        "DL1ABC K5TEST -12",
        "K5TEST DL1ABC 73",
        "<K5TEST> DL1ABC/P 73",
    ] {
        assert!(!rings(&parsed(text), OUR, DIAL), "{text} must not alert");
    }
    assert!(!rings(
        &directed(Some("K5TEST"), "<...>", "K5TEST <...> JO31"),
        OUR,
        DIAL
    ));
    // I26: a decode captured on a band we have since left never acts.
    let mut stale = test_decode();
    stale.captured_dial_hz = Some(7_074_000);
    assert!(!rings(&stale, OUR, DIAL));
    // D3: an unset callsign never matches.
    assert!(!rings(&test_decode(), "", DIAL));
    assert!(!rings(&parsed("N0CALL DL1ABC JO31"), "N0CALL", DIAL));

    // The typed destination decides, never the text.
    assert!(!rings(
        &directed(Some("W1AW"), "DL1ABC", "K5TEST DL1ABC JO31"),
        OUR,
        DIAL
    ));
    assert!(rings(
        &directed(Some("K5TEST"), "DL1ABC", "W1AW DL1ABC JO31"),
        OUR,
        DIAL
    ));
}

/// An i3=4 frame from compound-call PJ4/DL1ABC to our resolved hash, shaped
/// the way the native `parse_nonstd_call` leaves it: `standard_type` unset
/// and the closing token, if any, in `contest_exchange`.
fn nonstd_to_us(exchange: Option<&str>) -> DecodedMessage {
    let text = match exchange {
        Some(token) => format!("<K5TEST> PJ4/DL1ABC {token}"),
        None => "<K5TEST> PJ4/DL1ABC".to_string(),
    };
    let mut msg = DecodedMessage::new(
        Ft8Message {
            message_type: pancetta_ft8::message::MessageType::NonStdCall,
            standard_type: None,
            to_callsign: Some("<K5TEST>".into()),
            from_callsign: Some("PJ4/DL1ABC".into()),
            contest_exchange: exchange.map(Into::into),
            ..Default::default()
        },
        -8.0,
        1.0,
        1500.0,
        0.0,
    );
    msg.text = text;
    msg.captured_dial_hz = Some(DIAL);
    msg
}

#[test]
fn compound_call_73_is_not_a_call_after_dedupe_expires() {
    let mut d = build(bell_on_called(), true, OUR);
    assert!(
        d.on_decode(&nonstd_to_us(None), DIAL, &[]).0,
        "a compound call's first call to us rings"
    );
    backdate(&mut d, Duration::from_secs(301));
    assert!(
        !d.on_decode(&nonstd_to_us(Some("73")), DIAL, &[]).0,
        "a compound call's closing 73 must not ring"
    );
    for token in ["RRR", "RR73"] {
        assert!(
            build(bell_on_called(), true, OUR)
                .on_decode(&nonstd_to_us(Some(token)), DIAL, &[])
                .0,
            "a compound call's {token} still rings"
        );
    }
}

/// The `[alerts]` section of a config written before PAN-563 (AC10).
const PRE_CHANGE_ALERTS: &str = r#"
[alerts]
dedupe_secs = 300
[alerts.bell]
enabled = true
min_tier = "atno"
[alerts.ntfy]
enabled = true
server = "https://ntfy.sh"
topic = "dx"
min_tier = "atno"
[alerts.webhook]
enabled = true
url = "https://hooks.example.org/pancetta"
min_tier = "atno"
allow_private_targets = false
max_per_minute = 10
"#;

#[tokio::test]
async fn pre_change_alerts_config_sends_no_called_or_logged_alert() {
    let server = server_answering(200).await;
    let mut config = toml::from_str::<pancetta_config::Config>(PRE_CHANGE_ALERTS)
        .unwrap()
        .alerts;
    config.ntfy.server = server.uri();
    config.webhook.url = format!("{}/hook", server.uri());
    config.webhook.allow_private_targets = true;
    let mut d = build(config, true, OUR);
    let (bell, tasks) = d.on_decode(&test_decode(), DIAL, &[]);
    assert!(!bell && tasks.is_empty());
    let (bell, tasks) = d.on_logged(&logged("qso-1"));
    assert!(!bell && tasks.is_empty());
    assert!(requests(&server).await.is_empty());
}

#[tokio::test]
async fn each_target_on_called_is_independent() {
    for target in 0..3 {
        let server = server_answering(200).await;
        let mut config = ntfy_config(&server);
        let webhook = webhook_config(&server).webhook;
        config.webhook = webhook;
        config.bell.enabled = true;
        match target {
            0 => config.bell.on_called = true,
            1 => config.ntfy.on_called = true,
            _ => config.webhook.on_called = true,
        }
        let mut d = build(config.clone(), true, OUR);
        let (bell, tasks) = d.on_decode(&test_decode(), DIAL, &[]);
        assert_eq!(bell, target == 0, "target {target}");
        assert_eq!(tasks.len(), usize::from(target > 0), "target {target}");
        complete(tasks).await;
        let received = requests(&server).await;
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
                assert_eq!(body["type"], "called_me_alert");
                assert_eq!(body["source"], "pancetta");
                assert_eq!(body["version"], 1);
                assert_eq!(body["callsign"], "DL1ABC");
                assert!(body["entity"].as_str().unwrap().contains("Germany"));
                assert_eq!(body["band"], "20m");
                assert_eq!(body["audio_offset_hz"], 1500.0);
                assert_eq!(body["snr_db"], -8.0);
                assert_eq!(body["text"], "K5TEST DL1ABC JO31");
                assert!(body["utc_time"].is_string());
            }
        }
        if target == 0 {
            // The bell never rings without a TUI attached.
            assert!(
                !build(config, false, OUR)
                    .on_decode(&test_decode(), DIAL, &[])
                    .0
            );
        }
    }
}

#[tokio::test]
async fn paused_target_skips_called_and_logged_alerts() {
    let server = server_answering(500).await;
    let mut config = webhook_config(&server);
    config.webhook.on_called = true;
    config.webhook.on_logged = true;
    let mut d = build(config, false, OUR);
    for caller in ["DL1ABC", "OH2XYZ", "G4ABC"] {
        let decode = directed(Some(OUR), caller, &format!("{OUR} {caller} JO31"));
        let tasks = d.on_decode(&decode, DIAL, &[]).1;
        assert_eq!(tasks.len(), 1, "{caller}");
        complete(tasks).await;
    }
    assert_eq!(requests(&server).await.len(), 3);
    let fourth = directed(Some(OUR), "F5ABC", "K5TEST F5ABC JO31");
    assert!(d.on_decode(&fourth, DIAL, &[]).1.is_empty());
    assert!(d.on_logged(&logged("qso-paused")).1.is_empty());
    assert_eq!(requests(&server).await.len(), 3);

    d.delivery[1].lock().unwrap().paused_until = Some(Instant::now() - Duration::from_secs(1));
    let tasks = d.on_decode(&fourth, DIAL, &[]).1;
    assert_eq!(tasks.len(), 1);
    complete(tasks).await;
    assert_eq!(requests(&server).await.len(), 4);
}

#[tokio::test]
async fn called_and_logged_deliveries_never_block_the_caller() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/hook"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    let mut config = webhook_config(&server);
    config.webhook.on_called = true;
    config.webhook.on_logged = true;
    let mut d = build(config, false, OUR);

    let started = Instant::now();
    let (_, called) = d.on_decode(&test_decode(), DIAL, &[]);
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(called.len(), 1);
    assert!(!called[0].is_finished());

    let started = Instant::now();
    let (_, logged_tasks) = d.on_logged(&logged("qso-slow"));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(logged_tasks.len(), 1);
    assert!(!logged_tasks[0].is_finished());

    for task in called.into_iter().chain(logged_tasks) {
        task.abort();
    }
}
