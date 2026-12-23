// PAN-569: the heard-by client's five-minute floor, request shape, error
// hygiene and body budget.
use super::*;
use crate::test_support::{
    assert_error_omits, assert_network_error_omits, closed_port, ok_xml, serve_chunked,
    serve_recorded, served, STATUS_503,
};

const SCENARIO: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/pskreporter_heard_by_scenario.xml"
));

/// The one request target the client may send for K5TEST.
const EXPECTED_TARGET: &str =
    "/query?senderCallsign=K5TEST&flowStartSeconds=-1800&rronly=1&noactive=1";

/// A client for `addr` whose clock the test moves.
fn client_at(addr: std::net::SocketAddr) -> (HeardByClient, Arc<Mutex<Instant>>) {
    let clock = Arc::new(Mutex::new(Instant::now()));
    let client = HeardByClient::with_mock_base_url(&format!("http://{addr}/query"))
        .unwrap()
        .with_clock(Arc::clone(&clock));
    (client, clock)
}

fn advance(clock: &Mutex<Instant>, by: Duration) {
    let mut now = clock.lock().unwrap();
    *now += by;
}

fn requests(recorded: &Mutex<Vec<String>>) -> Vec<String> {
    recorded.lock().unwrap().clone()
}

#[test]
fn floor_is_five_minutes() {
    assert_eq!(MIN_QUERY_INTERVAL, Duration::from_secs(300));
    assert_eq!(QUERY_WINDOW_SECS, 1800);
    assert_eq!(HEARD_BY_MAX_BODY_BYTES, 1_048_576);
}

#[tokio::test]
async fn second_query_two_minutes_later_sends_nothing() {
    let (addr, recorded) = serve_recorded(vec![ok_xml(SCENARIO), ok_xml(SCENARIO)]);
    let (client, clock) = client_at(addr);

    let first = client.query("K5TEST").await;
    assert!(
        matches!(&first, QueryOutcome::Reports(r) if r.total == 2),
        "{first:?}"
    );
    assert_eq!(requests(&recorded).len(), 1);

    advance(&clock, Duration::from_secs(120));
    let second = client.query("K5TEST").await;
    match second {
        QueryOutcome::TooSoon { retry_in } => assert_eq!(retry_in, Duration::from_secs(180)),
        other => panic!("expected TooSoon, got {other:?}"),
    }
    assert_eq!(requests(&recorded).len(), 1, "no second request");
}

#[tokio::test]
async fn query_after_five_minutes_is_sent() {
    let (addr, recorded) = serve_recorded(vec![ok_xml(SCENARIO), ok_xml(SCENARIO)]);
    let (client, clock) = client_at(addr);

    assert!(matches!(
        client.query("K5TEST").await,
        QueryOutcome::Reports(_)
    ));
    advance(&clock, Duration::from_secs(299));
    assert!(matches!(
        client.query("K5TEST").await,
        QueryOutcome::TooSoon { retry_in } if retry_in == Duration::from_secs(1)
    ));
    advance(&clock, Duration::from_secs(1));
    let third = client.query("K5TEST").await;
    assert!(
        matches!(&third, QueryOutcome::Reports(r) if r.total == 2),
        "{third:?}"
    );
    assert_eq!(requests(&recorded).len(), 2);
}

#[tokio::test]
async fn failed_query_also_starts_the_floor() {
    let (addr, recorded) = serve_recorded(vec![STATUS_503.to_string(), ok_xml(SCENARIO)]);
    let (client, clock) = client_at(addr);

    assert!(matches!(
        client.query("K5TEST").await,
        QueryOutcome::Unavailable(_)
    ));
    advance(&clock, Duration::from_secs(120));
    assert!(matches!(
        client.query("K5TEST").await,
        QueryOutcome::TooSoon { retry_in } if retry_in == Duration::from_secs(180)
    ));
    assert_eq!(requests(&recorded).len(), 1);

    // A timeout or refused connection stamps the floor the same way.
    let (refused, clock) = client_at(closed_port());
    assert!(matches!(
        refused.query("K5TEST").await,
        QueryOutcome::Unavailable(_)
    ));
    advance(&clock, Duration::from_secs(1));
    assert!(matches!(
        refused.query("K5TEST").await,
        QueryOutcome::TooSoon { .. }
    ));
}

#[tokio::test]
async fn http_503_is_unavailable_and_names_no_url_or_callsign() {
    let (addr, _recorded) = serve_recorded(vec![STATUS_503.to_string()]);
    let (client, _clock) = client_at(addr);
    let QueryOutcome::Unavailable(err) = client.query("K5TEST").await else {
        panic!("expected Unavailable");
    };
    assert!(
        matches!(err.kind(), DxErrorInner::ExternalService(m) if m == "PSKReporter answered HTTP 503 Service Unavailable"),
        "{err:?}"
    );
    assert_error_omits(
        &err,
        &[
            "K5TEST",
            "retrieve.pskreporter.info",
            "senderCallsign",
            "127.0.0.1",
        ],
    );

    let (refused, _clock) = client_at(closed_port());
    let QueryOutcome::Unavailable(err) = refused.query("K5TEST").await else {
        panic!("expected Unavailable");
    };
    assert_network_error_omits(
        &err,
        &["K5TEST", "retrieve.pskreporter.info", "senderCallsign"],
    );
}

#[tokio::test]
async fn request_carries_only_the_four_parameters() {
    let (addr, recorded) = serve_recorded(vec![ok_xml(SCENARIO)]);
    let (client, _clock) = client_at(addr);
    assert!(matches!(
        client.query("k5test").await,
        QueryOutcome::Reports(_)
    ));

    let sent = requests(&recorded);
    assert_eq!(sent, vec![EXPECTED_TARGET.to_string()]);
    let query = sent[0].split_once('?').unwrap().1;
    let keys: Vec<&str> = query
        .split('&')
        .map(|pair| pair.split_once('=').unwrap().0)
        .collect();
    assert_eq!(
        keys,
        ["senderCallsign", "flowStartSeconds", "rronly", "noactive"]
    );
    assert!(!sent[0].contains("appcontact"));
    assert!(!sent[0].contains('@') && !sent[0].contains("%40"));
}

#[tokio::test]
async fn invalid_callsign_sends_nothing() {
    let (addr, recorded) = serve_recorded(vec![ok_xml(SCENARIO)]);
    let (client, _clock) = client_at(addr);
    for bad in ["", "   ", "K5TEST&appcontact=x@y", "EVIL\u{1b}"] {
        assert!(matches!(
            client.query(bad).await,
            QueryOutcome::Unavailable(_)
        ));
    }
    assert!(requests(&recorded).is_empty());
    // An invalid callsign did not use up the attempt.
    assert!(matches!(
        client.query("K5TEST").await,
        QueryOutcome::Reports(_)
    ));
}

#[tokio::test]
async fn oversized_reply_is_refused_at_one_mebibyte() {
    let (addr, h) = serve_chunked(
        "HTTP/1.1 200 OK\r\nContent-Type: text/xml",
        b"<receptionReports>",
        HEARD_BY_MAX_BODY_BYTES + 1,
    );
    let (client, _clock) = client_at(addr);
    let QueryOutcome::Unavailable(err) = client.query("K5TEST").await else {
        panic!("expected Unavailable");
    };
    assert!(
        matches!(err.kind(), DxErrorInner::ResponseTooLarge { limit } if *limit == 1_048_576),
        "got {err:?}"
    );
    served(h).await;
}

#[tokio::test]
async fn production_client_refuses_plain_http() {
    let (addr, recorded) = serve_recorded(vec![ok_xml(SCENARIO)]);
    let production = HeardByClient::new().unwrap();
    assert_eq!(
        production.base_url,
        "https://retrieve.pskreporter.info/query"
    );
    // The production HTTP settings pointed at a plaintext URL.
    let client = HeardByClient {
        client: HeardByClient::http_builder().no_proxy().build().unwrap(),
        base_url: format!("http://{addr}/query"),
        ..production
    };
    assert!(matches!(
        client.query("K5TEST").await,
        QueryOutcome::Unavailable(_)
    ));
    assert!(
        requests(&recorded).is_empty(),
        "plain HTTP must not be sent"
    );
}

#[test]
fn mock_base_url_accepts_only_loopback_http() {
    for ok in [
        "http://127.0.0.1:1/query",
        "http://[::1]:1/query",
        "http://localhost:1/query",
    ] {
        assert!(
            HeardByClient::with_mock_base_url(ok).is_ok(),
            "refused {ok}"
        );
    }
    for bad in [
        "https://127.0.0.1:1/query",
        "http://retrieve.pskreporter.info/query",
        "http://10.0.0.1/query",
        "http://192.168.1.1/query",
        "ftp://127.0.0.1/query",
        "not a url",
    ] {
        assert!(
            HeardByClient::with_mock_base_url(bad).is_err(),
            "accepted {bad}"
        );
    }
}
