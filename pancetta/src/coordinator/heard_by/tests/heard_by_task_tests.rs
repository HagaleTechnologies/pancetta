//! PAN-569: the heard-by task's transmit gate, start decision, snapshot
//! publishing and relay rule, against a local mock PSKReporter.

use super::*;
use std::time::Instant;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const SCENARIO_XML: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../test-support/fixtures/pskreporter_heard_by_scenario.xml"
));

/// 19:49:00 UTC on the fixture's day: one minute after G4AAA's report.
fn checked_at() -> UtcTimestamp {
    UtcTimestamp::from_second(1_797_968_940).expect("in range")
}

fn plus_secs(t: UtcTimestamp, secs: i64) -> UtcTimestamp {
    UtcTimestamp::from_second(t.as_second() + secs).expect("in range")
}

fn epoch_ms(t: UtcTimestamp) -> u64 {
    u64::try_from(t.as_millisecond()).expect("after the epoch")
}

struct Harness {
    task: HeardByTask,
    clock: Arc<Mutex<Instant>>,
    last_ptt_on_ms: Arc<AtomicU64>,
    shared: SharedHeardBy,
}

impl Harness {
    fn advance(&self, secs: u64) {
        let mut now = self.clock.lock().unwrap();
        *now += Duration::from_secs(secs);
    }

    fn snapshot(&self) -> (u64, Option<HeardBySnapshot>) {
        let shared = self.shared.lock().unwrap();
        (shared.revision, shared.snapshot.clone())
    }
}

fn harness(base_url: &str, home: Option<&str>) -> Harness {
    let clock = Arc::new(Mutex::new(Instant::now()));
    let client = HeardByClient::with_mock_base_url(base_url)
        .expect("loopback mock url")
        .with_clock(clock.clone());
    let last_ptt_on_ms = Arc::new(AtomicU64::new(0));
    let shared = new_shared();
    let task = HeardByTask::new(
        client,
        "K5TEST".to_string(),
        home.map(|g| GridSquare::new(g).expect("valid grid")),
        last_ptt_on_ms.clone(),
        shared.clone(),
    );
    Harness {
        task,
        clock,
        last_ptt_on_ms,
        shared,
    }
}

async fn scenario_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/query"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/xml")
                .set_body_string(SCENARIO_XML),
        )
        .mount(&server)
        .await;
    server
}

async fn request_count(server: &MockServer) -> usize {
    server.received_requests().await.unwrap_or_default().len()
}

fn row<'a>(reply: &'a HeardByReply, call: &str) -> &'a HeardByRow {
    reply
        .rows
        .iter()
        .find(|r| r.callsign == call)
        .unwrap_or_else(|| panic!("no row for {call} in {reply:?}"))
}

#[tokio::test]
async fn scenario_reply_becomes_rows_with_distance() {
    let server = scenario_server().await;
    let mut h = harness(&format!("{}/query", server.uri()), Some("EM12kx"));
    let now = checked_at();
    h.last_ptt_on_ms
        .store(epoch_ms(now) - 60_000, Ordering::Release);

    assert_eq!(h.task.fire(now).await, Fired::Reports);
    assert_eq!(request_count(&server).await, 1);

    let (_, snapshot) = h.snapshot();
    let snapshot = snapshot.expect("a snapshot is published");
    assert!(snapshot.transmitted_recently);
    assert_eq!(snapshot.unavailable_since, None);
    let reply = snapshot.last_good.expect("the reply is kept");
    assert_eq!(reply.checked_at, now);
    assert_eq!(reply.rows.len(), 2);
    assert_eq!(reply.total, 2);
    let ja = row(&reply, "JA1BBB");
    assert_eq!(ja.snr_db, Some(-18));
    assert_eq!(ja.distance_km, Some(10_354));
    assert_eq!(ja.frequency_hz, 14_075_130);
    let g = row(&reply, "G4AAA");
    assert_eq!(g.snr_db, Some(-10));
    assert_eq!(g.distance_km, Some(7_644));
    assert_eq!(g.frequency_hz, 14_075_123);
}

#[tokio::test]
async fn refresh_inside_the_floor_sends_nothing_and_keeps_saved_reports() {
    let server = scenario_server().await;
    let mut h = harness(&format!("{}/query", server.uri()), Some("EM12kx"));
    let t0 = checked_at();
    h.last_ptt_on_ms
        .store(epoch_ms(t0) - 60_000, Ordering::Release);

    assert_eq!(h.task.fire(t0).await, Fired::Reports);
    let (revision, before) = h.snapshot();

    // Opening the view two minutes later asks for a refresh.
    h.advance(120);
    assert_eq!(h.task.fire(plus_secs(t0, 120)).await, Fired::TooSoon);
    assert_eq!(request_count(&server).await, 1, "no second request");

    let (revision_after, after) = h.snapshot();
    assert_eq!(revision_after, revision, "the revision does not move");
    assert_eq!(after, before);
    let reply = after.unwrap().last_good.unwrap();
    assert_eq!(reply.checked_at, t0);
    assert_eq!(reply.rows.len(), 2);
}

#[test]
fn transmit_gate_table() {
    let now = 10_000_000_000_u64;
    assert!(!transmitted_recently(0, now), "never keyed");
    assert!(
        !transmitted_recently(now - 1_800_001, now),
        "just over 30 min"
    );
    assert!(transmitted_recently(now - 1_800_000, now), "exactly 30 min");
    assert!(transmitted_recently(now - 300_000, now), "5 min");
}

#[tokio::test]
async fn no_request_without_a_transmission_in_the_last_30_minutes() {
    let server = scenario_server().await;
    let mut h = harness(&format!("{}/query", server.uri()), Some("EM12kx"));
    let now = checked_at();

    // Never keyed.
    h.last_ptt_on_ms.store(0, Ordering::Release);
    assert_eq!(h.task.fire(now).await, Fired::NotTransmitting);
    assert_eq!(request_count(&server).await, 0);
    let (_, snapshot) = h.snapshot();
    assert!(!snapshot.expect("published").transmitted_recently);

    // Keyed 31 minutes ago.
    h.last_ptt_on_ms
        .store(epoch_ms(now) - 31 * 60_000, Ordering::Release);
    assert_eq!(h.task.fire(now).await, Fired::NotTransmitting);
    assert_eq!(request_count(&server).await, 0);
    let (_, snapshot) = h.snapshot();
    assert!(!snapshot.expect("published").transmitted_recently);

    // Keyed 5 minutes ago.
    h.last_ptt_on_ms
        .store(epoch_ms(now) - 5 * 60_000, Ordering::Release);
    assert_eq!(h.task.fire(now).await, Fired::Reports);
    assert_eq!(request_count(&server).await, 1);
}

#[tokio::test]
async fn a_503_keeps_the_last_good_reports_and_marks_unavailable() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/query"))
        .respond_with(ResponseTemplate::new(200).set_body_string(SCENARIO_XML))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/query"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let mut h = harness(&format!("{}/query", server.uri()), Some("EM12kx"));
    let t0 = checked_at();
    h.last_ptt_on_ms
        .store(epoch_ms(t0) - 60_000, Ordering::Release);

    assert_eq!(h.task.fire(t0).await, Fired::Reports);
    h.advance(301);
    let t1 = plus_secs(t0, 301);
    assert_eq!(h.task.fire(t1).await, Fired::Unavailable);
    assert_eq!(request_count(&server).await, 2);

    let (_, snapshot) = h.snapshot();
    let snapshot = snapshot.unwrap();
    assert_eq!(snapshot.unavailable_since, Some(t1));
    assert!(snapshot.transmitted_recently);
    let reply = snapshot.last_good.expect("the last good reply stays");
    assert_eq!(reply.checked_at, t0);
    assert_eq!(reply.rows.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hung_service_does_not_stall_other_tasks() {
    // A server that accepts and never answers.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hold = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });

    let ticks = Arc::new(AtomicU64::new(0));
    let ticker = {
        let ticks = ticks.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                ticks.fetch_add(1, Ordering::Relaxed);
            }
        })
    };

    let mut h = harness(&format!("http://{addr}/query"), Some("EM12kx"));
    let now = checked_at();
    h.last_ptt_on_ms
        .store(epoch_ms(now) - 60_000, Ordering::Release);

    let started = Instant::now();
    let fired = tokio::time::timeout(Duration::from_secs(5), h.task.fire(now))
        .await
        .expect("the mock client's 2 s timeout ends the query");
    assert_eq!(fired, Fired::Unavailable);
    assert!(started.elapsed() < Duration::from_secs(4));
    let ticked = ticks.load(Ordering::Relaxed);
    assert!(
        ticked >= 50,
        "the other task kept ticking while the query hung ({ticked} ticks)"
    );
    ticker.abort();
    hold.abort();
}

#[test]
fn start_decision_table() {
    let mut config = pancetta_config::Config::default();
    assert_eq!(heard_by_start(&config, false), HeardByStart::Off);
    assert_eq!(heard_by_start(&config, true), HeardByStart::Off);

    config.network.psk_reporter.heard_by.enabled = true;
    assert_eq!(heard_by_start(&config, true), HeardByStart::Replay);

    // The shipped default callsign.
    assert_eq!(config.station.callsign, "N0CALL");
    assert_eq!(heard_by_start(&config, false), HeardByStart::NoCallsign);
    for bad in [
        "",
        "   ",
        "EVIL\u{1b}[31m",
        "K5 TEST",
        "ABCDEFGHIJKLMNOPQRSTU",
    ] {
        config.station.callsign = bad.to_string();
        assert_eq!(
            heard_by_start(&config, false),
            HeardByStart::NoCallsign,
            "{bad:?}"
        );
    }

    config.station.callsign = " k5test ".to_string();
    config.station.grid_square = "EM12kx".to_string();
    assert_eq!(
        heard_by_start(&config, false),
        HeardByStart::Run {
            callsign: "K5TEST".to_string(),
            home: Some(GridSquare::new("EM12kx").unwrap()),
        }
    );

    // Uploads on does not start the query.
    let mut uploads_only = pancetta_config::Config::default();
    uploads_only.network.psk_reporter.enabled = true;
    uploads_only.station.callsign = "K5TEST".to_string();
    assert_eq!(heard_by_start(&uploads_only, false), HeardByStart::Off);
}

#[tokio::test]
async fn default_station_grid_gives_unknown_distances() {
    assert_eq!(home_grid("AA00aa"), None);
    assert_eq!(home_grid("aa00AA"), None);
    assert_eq!(home_grid("ZZ99"), None);
    assert_eq!(
        home_grid("EM12kx"),
        Some(GridSquare::new("EM12kx").unwrap())
    );

    let server = scenario_server().await;
    let mut h = harness(&format!("{}/query", server.uri()), None);
    let now = checked_at();
    h.last_ptt_on_ms
        .store(epoch_ms(now) - 60_000, Ordering::Release);
    assert_eq!(h.task.fire(now).await, Fired::Reports);
    let reply = h.snapshot().1.unwrap().last_good.unwrap();
    assert!(reply.rows.iter().all(|r| r.distance_km.is_none()));
}

#[test]
fn relay_sends_only_changed_snapshots() {
    let shared = new_shared();
    let mut sent = None;
    assert_eq!(
        heard_by_update(&shared, &mut sent),
        None,
        "nothing published"
    );

    let snapshot = HeardBySnapshot {
        last_good: None,
        unavailable_since: None,
        transmitted_recently: false,
    };
    {
        let mut s = shared.lock().unwrap();
        s.revision = 1;
        s.snapshot = Some(snapshot.clone());
    }
    assert_eq!(heard_by_update(&shared, &mut sent), Some(snapshot.clone()));
    assert_eq!(heard_by_update(&shared, &mut sent), None, "unchanged");

    let changed = HeardBySnapshot {
        transmitted_recently: true,
        ..snapshot
    };
    {
        let mut s = shared.lock().unwrap();
        s.revision = 2;
        s.snapshot = Some(changed.clone());
    }
    assert_eq!(heard_by_update(&shared, &mut sent), Some(changed));
    assert_eq!(heard_by_update(&shared, &mut sent), None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refresh_wakes_the_loop() {
    let server = scenario_server().await;
    let h = harness(&format!("{}/query", server.uri()), Some("EM12kx"));
    // The loop reads the real clock for the transmit gate.
    h.last_ptt_on_ms
        .store(super::super::now_epoch_ms(), Ordering::Release);
    let clock = h.clock.clone();
    let refresh = Arc::new(Notify::new());
    let shutdown = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(run_heard_by_loop(
        h.task,
        refresh.clone(),
        shutdown.clone(),
        Duration::from_secs(3_600),
    ));

    // The first timer tick fires at start.
    let deadline = Instant::now() + Duration::from_secs(2);
    while request_count(&server).await < 1 {
        assert!(Instant::now() < deadline, "the first tick never queried");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Past the floor, a refresh wakes the loop long before the next tick.
    *clock.lock().unwrap() += Duration::from_secs(301);
    refresh.notify_one();
    let deadline = Instant::now() + Duration::from_secs(2);
    while request_count(&server).await < 2 {
        assert!(Instant::now() < deadline, "the refresh never woke the loop");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    shutdown.store(true, Ordering::Release);
    handle.abort();
}

#[test]
fn timer_period_clears_the_floor() {
    assert!(QUERY_TIMER > pancetta_dx::pskreporter::heard_by::MIN_QUERY_INTERVAL);
    assert_eq!(QUERY_TIMER, Duration::from_secs(310));
}

#[test]
fn only_a_refresh_that_sent_restarts_the_timer() {
    for (from_refresh, fired, restarts) in [
        (true, Fired::Reports, true),
        (true, Fired::Unavailable, true),
        (true, Fired::TooSoon, false),
        (true, Fired::NotTransmitting, false),
        (false, Fired::Reports, false),
        (false, Fired::Unavailable, false),
        (false, Fired::TooSoon, false),
        (false, Fired::NotTransmitting, false),
    ] {
        assert_eq!(
            restarts_timer(from_refresh, fired),
            restarts,
            "from_refresh={from_refresh}, fired={fired:?}"
        );
    }
}
