//! PAN-385: the all-band needed-activity poll (AC15, AC16).

use super::tests::{cfg, mount, TOKEN};
use super::*;
use pancetta_core::time::UtcTimestamp;
use pancetta_qso::priority::WorkedStationLookup;
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const NOW: i64 = 1_800_000_000;

fn group(call: &str, band: &str, mode: &str, dxcc: u32, last_seen: i64) -> SpotGroup {
    SpotGroup {
        dx_call: call.to_string(),
        band: band.to_string(),
        mode: mode.to_string(),
        dx_dxcc: dxcc,
        dx_entity_name: String::new(),
        dx_continent: String::new(),
        dx_cq_zone: 0,
        dx_grid: None,
        rarity_rank: Some(1),
        rarity_tier: String::new(),
        frequency: 0,
        best_snr: Some(-5),
        reporter_count: 3,
        sources: Vec::new(),
        first_seen: last_seen,
        last_seen,
        confidence: 1.0,
        is_notable: true,
        notable_type: None,
    }
}

fn counts(band: Band, needed_entities: u32, atno_entities: u32) -> BandOpportunity {
    BandOpportunity {
        band,
        needed_entities,
        atno_entities,
    }
}

#[test]
fn count_needed_by_band_counts_fresh_distinct_digital_entities() {
    let fresh = NOW - 30;
    let groups = vec![
        group("A1A", "17m", "FT8", 1, fresh),
        group("A1B", "17m", "ft8", 1, fresh),
        group("A2A", "17m", "FT4", 2, fresh),
        group("A3A", "17m", "FT8", 3, fresh),
        group("A4A", "17m", "CW", 4, fresh),
        group("A4B", "17m", "FT8", 4, NOW - 660),
        group("A1C", "17M", "FT8", 1, fresh),
        group("A5A", "20m", "FT8", 5, fresh),
        group("A1D", "15m", "FT8", 1, fresh),
    ];
    let needed = HashMap::from([
        (
            Band::Band17m,
            HashMap::from([(1, false), (2, true), (4, false)]),
        ),
        (Band::Band20m, HashMap::from([(9, false)])),
    ]);
    let got = count_needed_by_band(&groups, &needed, &[Band::Band20m, Band::Band17m], NOW);
    assert_eq!(
        got,
        vec![counts(Band::Band20m, 0, 0), counts(Band::Band17m, 2, 1)]
    );
}

#[test]
fn count_needed_by_band_omits_a_band_whose_needed_set_has_not_loaded() {
    // 20m's needed fetch failed: its counts are unknown, not zero, so the
    // scheduler cannot read a tie as "0 on 20m".
    let fresh = NOW - 30;
    let groups = vec![
        group("A1A", "17m", "FT8", 1, fresh),
        group("A2A", "17m", "FT8", 2, fresh),
        group("A5A", "20m", "FT8", 5, fresh),
        group("A6A", "20m", "FT8", 6, fresh),
    ];
    let needed = HashMap::from([(Band::Band17m, HashMap::from([(1, false), (2, false)]))]);
    let got = count_needed_by_band(&groups, &needed, &[Band::Band20m, Band::Band17m], NOW);
    assert_eq!(got, vec![counts(Band::Band17m, 2, 0)]);
}

fn spot_json(call: &str, band: &str, mode: &str, dxcc: u32, last_seen: i64) -> serde_json::Value {
    serde_json::json!({
        "dxCall": call,
        "band": band,
        "mode": mode,
        "dxDxcc": dxcc,
        "dxEntityName": "",
        "dxContinent": "",
        "dxCqZone": 0,
        "dxGrid": null,
        "rarityRank": 1,
        "rarityTier": "",
        "frequency": 18_100_000,
        "bestSnr": -5,
        "reporterCount": 3,
        "sources": [],
        "firstSeen": last_seen,
        "lastSeen": last_seen,
        "confidence": 1.0,
        "isNotable": true,
        "notableType": null,
    })
}

fn needed_ids_json(rows: &[(u32, bool)]) -> serde_json::Value {
    serde_json::json!({
        "needed": rows
            .iter()
            .map(|(id, atno)| serde_json::json!({"entityId": id, "name": "", "prefix": "", "atno": atno}))
            .collect::<Vec<_>>()
    })
}

const CALLS_17M: [&str; 3] = ["JA1ABC", "DL1ABC", "VK2ABC"];

/// A cqdx server whose startup loads succeed, with per-band needed sets for
/// 17m (`{1, 2 ATNO}`) and 20m (`{9}`), and `spots` answering
/// `spots_status` exactly `spots_expect` times (`None` = at least once).
async fn opportunity_server(spots_status: u16, spots_expect: Option<u64>) -> MockServer {
    let server = MockServer::start().await;
    for (band, rows) in [
        ("17m", vec![(1, false), (2, true)]),
        ("20m", vec![(9, false)]),
    ] {
        Mock::given(method("GET"))
            .and(path("/api/v1/entities/needed"))
            .and(query_param("band", band))
            .respond_with(ResponseTemplate::new(200).set_body_json(needed_ids_json(&rows)))
            .with_priority(1)
            .expect(1..)
            .mount(&server)
            .await;
    }
    // Startup's all-band fetch (no `band` parameter).
    mount(
        &server,
        "/api/v1/entities/needed",
        200,
        needed_ids_json(&[(1, false)]),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities",
        200,
        serde_json::json!({"entities": []}),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities/needed-grids",
        200,
        serde_json::json!({"grids": []}),
    )
    .await;
    let now = UtcTimestamp::now().as_second() - 30;
    let body = serde_json::json!({"groups": [
        spot_json(CALLS_17M[0], "17m", "FT8", 1, now),
        spot_json(CALLS_17M[1], "17m", "FT4", 2, now),
        spot_json(CALLS_17M[2], "17m", "FT8", 3, now),
        spot_json("W1AW", "20m", "FT8", 5, now),
    ]});
    let template = if spots_status == 200 {
        ResponseTemplate::new(200).set_body_json(body)
    } else {
        ResponseTemplate::new(spots_status)
    };
    let mock = Mock::given(method("GET"))
        .and(path("/api/v1/spots"))
        .and(query_param("live", "true"))
        .respond_with(template);
    let mock = match spots_expect {
        Some(n) => mock.expect(n),
        None => mock.expect(1..),
    };
    mock.mount(&server).await;
    server
}

async fn started_bridge(
    server: &MockServer,
    poll_interval_secs: u64,
) -> (Arc<CqdxBridge>, Arc<CachedStationLookup>) {
    let lookup = Arc::new(CachedStationLookup::new());
    let config = pancetta_config::network::CqdxConfig {
        poll_interval_secs,
        ..cfg(&server.uri(), Some(TOKEN))
    };
    let bridge = Arc::new(CqdxBridge::from_config(&config, lookup.clone()).unwrap());
    bridge.startup().await.unwrap();
    assert!(!bridge.pending().blocked);
    (bridge, lookup)
}

/// PAN-560: like `started_bridge`, but the client carries no request
/// timeout. The back-off test pauses Tokio time while requests are in
/// flight; a paused clock auto-advances across a pending timeout timer
/// while the real wiremock response is still on its way, which would turn
/// the recovery fetch into a transport error and end the pass.
async fn started_bridge_without_timeout(
    server: &MockServer,
    poll_interval_secs: u64,
) -> (Arc<CqdxBridge>, Arc<CachedStationLookup>) {
    let lookup = Arc::new(CachedStationLookup::new());
    let config = pancetta_config::network::CqdxConfig {
        poll_interval_secs,
        ..cfg(&server.uri(), Some(TOKEN))
    };
    let client = CqdxClient::new_without_request_timeout(
        config.base_url.clone(),
        config.token.clone().unwrap_or_default(),
    )
    .unwrap();
    let bridge =
        Arc::new(CqdxBridge::from_config_with_client(&config, lookup.clone(), client).unwrap());
    bridge.startup().await.unwrap();
    assert!(!bridge.pending().blocked);
    (bridge, lookup)
}

fn spawn_for(bridge: &Arc<CqdxBridge>) -> tokio::task::JoinHandle<()> {
    bridge.spawn_opportunity_poller(
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        vec![Band::Band20m, Band::Band17m],
    )
}

async fn wait_for_snapshot(bridge: &CqdxBridge) -> OpportunitySnapshot {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(snapshot) = bridge.band_opportunities().await {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "no snapshot within 2 s");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// PAN-560: `wait_for_snapshot` for a paused clock. Pacing on
/// `tokio::time::sleep` would hand the paused clock a 25 ms timer to
/// auto-advance across while a real response is in flight; a blocking
/// sleep instead inhibits auto-advance, freezing the mock clock while the
/// poller's real HTTP completes.
async fn wait_for_snapshot_paused(bridge: &CqdxBridge) -> OpportunitySnapshot {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(snapshot) = bridge.band_opportunities().await {
            return snapshot;
        }
        assert!(Instant::now() < deadline, "no snapshot within 30 s");
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(25)))
            .await
            .unwrap();
    }
}

/// PAN-560: wait, on a paused clock, until the opportunity poller has
/// finished a pass numbered above `before`. `tokio::time::advance` moves
/// the clock and wakes the poller's interval burst without running it, so
/// an assertion made straight after an advance can hold before the poller
/// has checked any band. One finished pass proves the poller checked
/// every band at the held clock (the count rises only after the band
/// loop, and any fetch the pass made has completed by then). Blocking
/// pacing, as in [`wait_for_snapshot_paused`], holds the clock at the
/// checkpoint while the pass catches up.
async fn wait_for_poll_pass_paused(bridge: &CqdxBridge, before: u64) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while bridge.opportunity_poll_pass_count() <= before {
        assert!(
            Instant::now() < deadline,
            "poller did not finish a pass at the held clock"
        );
        tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(25)))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn opportunity_poller_builds_a_snapshot_from_all_band_spots() {
    let server = opportunity_server(200, None).await;
    let (bridge, _lookup) = started_bridge(&server, 10).await;
    let before = UtcTimestamp::now();
    let handle = spawn_for(&bridge);
    let snapshot = wait_for_snapshot(&bridge).await;
    handle.abort();
    assert!(snapshot.as_of >= before, "as_of is the spots fetch time");
    assert_eq!(
        snapshot.bands,
        vec![counts(Band::Band20m, 0, 0), counts(Band::Band17m, 2, 1)]
    );
    let requests = server.received_requests().await.unwrap();
    let spots: Vec<_> = requests
        .iter()
        .filter(|r| r.url.path() == "/api/v1/spots")
        .collect();
    assert!(!spots.is_empty());
    for r in spots {
        assert!(
            r.url.query_pairs().all(|(k, _)| k != "band" && k != "mode"),
            "all-band poll must not filter: {}",
            r.url
        );
    }
    server.verify().await;
}

#[tokio::test]
async fn opportunity_poller_leaves_callsign_maps_alone() {
    let server = opportunity_server(200, None).await;
    let (bridge, lookup) = started_bridge(&server, 10).await;
    let handle = spawn_for(&bridge);
    wait_for_snapshot(&bridge).await;
    handle.abort();
    for call in CALLS_17M {
        assert_eq!(lookup.rarity(call), 0.5, "{call}: rarity written");
        assert!(!lookup.is_notable(call), "{call}: notable written");
        assert_eq!(
            lookup.network_snr(call),
            None,
            "{call}: network SNR written"
        );
        assert_eq!(
            lookup.network_last_seen(call),
            None,
            "{call}: network last-seen written"
        );
    }
    assert!(bridge.cache().read().await.spot_groups().is_empty());
}

#[tokio::test]
async fn opportunity_poller_stops_after_a_permanent_error() {
    let server = opportunity_server(401, Some(1)).await;
    let (bridge, _lookup) = started_bridge(&server, 1).await;
    let handle = spawn_for(&bridge);
    tokio::time::sleep(Duration::from_millis(2300)).await;
    handle.abort();
    assert!(
        bridge.pending().blocked,
        "401 on spots must block the session"
    );
    assert!(bridge.band_opportunities().await.is_none());
    server.verify().await;
}

#[test]
fn needed_set_refresh_and_retry_are_per_band() {
    let start = tokio::time::Instant::now();
    let mut band = OpportunityNeededBand::default();
    assert!(band.due(start));
    band.set = Some(HashMap::from([(1, false)]));
    band.loaded_at = Some(start);
    assert!(!band.due(start + Duration::from_secs(599)));
    assert!(band.due(start + Duration::from_secs(600)));
    band.retry_at = Some(start + Duration::from_secs(660));
    assert!(!band.due(start + Duration::from_secs(659)));
    assert!(band.due(start + Duration::from_secs(660)));
    assert!(band.usable(start + Duration::from_secs(1199)).is_some());
    assert!(band.usable(start + Duration::from_secs(1200)).is_none());
    band.set = Some(HashMap::from([(2, true)]));
    band.loaded_at = Some(start + Duration::from_secs(660));
    band.retry_at = None;
    assert!(!band.due(start + Duration::from_secs(1259)));
    assert!(band.due(start + Duration::from_secs(1260)));
    assert_eq!(
        band.usable(start + Duration::from_secs(1260))
            .unwrap()
            .get(&2),
        Some(&true)
    );
}

#[tokio::test(start_paused = true)]
async fn opportunity_snapshot_omits_expired_needed_sets() {
    let now = tokio::time::Instant::now();
    let published = PublishedOpportunities {
        snapshot: OpportunitySnapshot {
            as_of: UtcTimestamp::now(),
            bands: vec![counts(Band::Band20m, 0, 0), counts(Band::Band17m, 2, 1)],
        },
        expires: HashMap::from([
            (Band::Band20m, now + Duration::from_secs(1200)),
            (Band::Band17m, now + Duration::from_secs(600)),
        ]),
    };
    assert_eq!(published.current(now).unwrap().bands.len(), 2);
    tokio::time::advance(Duration::from_secs(600)).await;
    assert_eq!(
        published
            .current(tokio::time::Instant::now())
            .unwrap()
            .bands,
        vec![counts(Band::Band20m, 0, 0)]
    );
    tokio::time::advance(Duration::from_secs(600)).await;
    assert!(published.current(tokio::time::Instant::now()).is_none());
}

#[tokio::test]
async fn opportunity_poller_stops_after_permanent_needed_error() {
    let server = MockServer::start().await;
    mount(
        &server,
        "/api/v1/entities/needed",
        200,
        needed_ids_json(&[(1, false)]),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities",
        200,
        serde_json::json!({"entities": []}),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities/needed-grids",
        200,
        serde_json::json!({"grids": []}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/entities/needed"))
        .and(query_param("band", "20m"))
        .respond_with(ResponseTemplate::new(401))
        .with_priority(1)
        .expect(1)
        .mount(&server)
        .await;
    let (bridge, _) = started_bridge(&server, 1).await;
    let handle = bridge.spawn_opportunity_poller(
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        vec![Band::Band20m, Band::Band17m],
    );
    tokio::time::sleep(Duration::from_millis(2200)).await;
    handle.abort();
    assert!(bridge.pending().blocked);
    assert!(bridge.band_opportunities().await.is_none());
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.iter().any(|r| r.url.path() == "/api/v1/spots"
        || r.url.query_pairs().any(|(k, v)| k == "band" && v == "17m")));
    server.verify().await;
}

#[tokio::test]
async fn opportunity_poller_backs_off_and_recovers_from_needed_500s() {
    use std::sync::atomic::AtomicUsize;
    let server = MockServer::start().await;
    mount(
        &server,
        "/api/v1/entities/needed",
        200,
        needed_ids_json(&[(1, false)]),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities",
        200,
        serde_json::json!({"entities": []}),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities/needed-grids",
        200,
        serde_json::json!({"grids": []}),
    )
    .await;
    let attempts = Arc::new(AtomicUsize::new(0));
    // PAN-561: when the server served the first 500. The poller stamps that
    // band's 60 s retry deadline only after reading the response, so every
    // deadline it holds is later than this instant plus 60 s.
    let first_500_at = Arc::new(std::sync::OnceLock::<Instant>::new());
    for band in ["20m", "17m"] {
        let attempts = attempts.clone();
        let first_500_at = first_500_at.clone();
        Mock::given(method("GET"))
            .and(path("/api/v1/entities/needed"))
            .and(query_param("band", band))
            .respond_with(move |_: &wiremock::Request| {
                if attempts.fetch_add(1, Ordering::SeqCst) < 2 {
                    first_500_at.get_or_init(Instant::now);
                    ResponseTemplate::new(500)
                } else {
                    ResponseTemplate::new(200).set_body_json(needed_ids_json(&[(1, false)]))
                }
            })
            .with_priority(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/v1/spots"))
        .and(query_param("live", "true"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"groups": [
                spot_json("JA1ABC", "17m", "FT8", 1, UtcTimestamp::now().as_second()),
            ]})),
        )
        .mount(&server)
        .await;
    let (bridge, _) = started_bridge_without_timeout(&server, 1).await;
    let handle = spawn_for(&bridge);
    // Wait for the poller to have processed both 500 responses, not just
    // for the server to have served them: the pass count rises only after
    // the band loop ends, and both stamps happen inside it. Pausing before
    // the second stamp would freeze that band's 60 s deadline 59 s late.
    let deadline = Instant::now() + Duration::from_secs(30);
    while bridge.opportunity_poll_pass_count() < 1 {
        assert!(
            Instant::now() < deadline,
            "first poller pass did not finish"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(bridge.band_opportunities().await.is_none());
    let first_500_at = *first_500_at.get().expect("a 500 was served");
    tokio::time::pause();
    // PAN-561: read the real time since the first 500 only after pausing,
    // so it covers at least the gap between that 500 and the frozen clock.
    let since_first_500 = first_500_at.elapsed();
    // Capture the pass count while the clock is still frozen at the pause:
    // the checkpoint below must wait for a pass the poller runs AT that
    // checkpoint, and pre-advance passes can number more than one when the
    // first pass ran long enough to owe interval catch-up ticks.
    let passes_before = bridge.opportunity_poll_pass_count();
    // Hold the clock exactly 60 s after the first 500 was served, not 59 s
    // after the pause: the real time before the pause is uncontrolled, so
    // a pause-anchored checkpoint sits short of 60 s by that gap and, after
    // a stall of a second or more, crosses the deadlines. Each deadline is
    // later than this checkpoint, because the poller stamps it after
    // reading its 500.
    let to_checkpoint = Duration::from_secs(60)
        .checked_sub(since_first_500)
        .expect("the clock paused within 60 s of the first 500");
    tokio::time::advance(to_checkpoint).await;
    // Hold the clock there until the poller has checked both bands:
    // `advance` wakes the poller's interval burst without running it, so
    // without this wait the assertion below can pass before the poller
    // had any chance to retry, proving nothing.
    wait_for_poll_pass_paused(&bridge, passes_before).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "retry must wait 60 s");
    // Move to 61 s after the pause: past both deadlines (each stamped
    // before the pause) by more than one poll interval.
    tokio::time::advance(Duration::from_secs(61) - to_checkpoint).await;
    let snapshot = wait_for_snapshot_paused(&bridge).await;
    handle.abort();
    assert_eq!(
        snapshot.bands,
        vec![counts(Band::Band20m, 0, 0), counts(Band::Band17m, 1, 0)]
    );
}

async fn opportunity_transport_case(poll_interval_secs: u64) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::Mutex;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = requests.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buf = [0_u8; 8192];
                let mut used = 0;
                while used < buf.len() {
                    let n = socket.read(&mut buf[used..]).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    used += n;
                    if buf[..used].windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                        break;
                    }
                }
                let head = String::from_utf8_lossy(&buf[..used]);
                let target = head
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .to_string();
                seen.lock().await.push(target.clone());
                if target.contains("band=17m") {
                    return;
                }
                let body = if target.starts_with("/api/v1/spots") {
                    serde_json::json!({"groups": [spot_json("JA1ABC", "15m", "FT8", 7,
                        UtcTimestamp::now().as_second())]})
                } else if target.starts_with("/api/v1/entities/needed-grids") {
                    serde_json::json!({"grids": []})
                } else if target.starts_with("/api/v1/entities/needed") {
                    if target.contains("band=15m") {
                        needed_ids_json(&[(7, false)])
                    } else {
                        needed_ids_json(&[(9, false)])
                    }
                } else {
                    serde_json::json!({"entities": []})
                };
                let bytes = body.to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    bytes.len(),
                    bytes
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            });
        }
    });
    let lookup = Arc::new(CachedStationLookup::new());
    let config = pancetta_config::network::CqdxConfig {
        poll_interval_secs,
        ..cfg(&url, Some(TOKEN))
    };
    let bridge = Arc::new(CqdxBridge::from_config(&config, lookup).unwrap());
    bridge.startup().await.unwrap();
    let handle = bridge.spawn_opportunity_poller(
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
        vec![Band::Band20m, Band::Band17m, Band::Band15m],
    );
    tokio::time::sleep(Duration::from_secs(poll_interval_secs) + Duration::from_millis(300)).await;
    let snapshot = bridge.band_opportunities().await.unwrap();
    handle.abort();
    server.abort();
    assert_eq!(
        snapshot.bands,
        vec![counts(Band::Band20m, 0, 0), counts(Band::Band15m, 1, 0)]
    );
    let got = requests.lock().await;
    let failed: Vec<_> = got
        .iter()
        .enumerate()
        .filter(|(_, r)| r.contains("band=17m"))
        .collect();
    assert_eq!(failed.len(), if poll_interval_secs > 60 { 2 } else { 1 });
    let later_band = got
        .iter()
        .position(|r| r.contains("band=15m"))
        .expect("15m loaded");
    assert!(later_band > failed[0].0);
    if failed.len() == 2 {
        assert!(later_band < failed[1].0);
    }
    assert!(
        got.iter()
            .filter(|r| r.starts_with("/api/v1/spots"))
            .count()
            >= 2
    );
}

#[tokio::test]
async fn opportunity_poller_keeps_polling_after_needed_transport_error() {
    opportunity_transport_case(1).await;
}

#[tokio::test]
async fn opportunity_poller_resumes_after_transport_error_with_long_poll_interval() {
    opportunity_transport_case(61).await;
}
