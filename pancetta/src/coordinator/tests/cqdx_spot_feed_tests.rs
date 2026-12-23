//! PAN-562: cqdx.io live spots reach DX Hunter. The coordinator keeps the
//! TUI message sender it opens in `start_tui_pipeline` and hands it to the
//! cqdx spot poller started by `start_cqdx_component`. A headless run, or a
//! TUI that has gone away, never blocks the poller.

use crate::coordinator::ApplicationCoordinator;
use pancetta_config::Config;
use pancetta_tui::tui_runner::TuiMessage;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const TOKEN: &str = "pat_0123456789abcdef";

/// Ceiling for every wait below; passing runs take well under a second.
const WAIT: Duration = Duration::from_secs(10);

async fn mount(server: &MockServer, route: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

/// A cqdx.io mock: empty startup lists (so the needed list loads) and one
/// live spot group, ZL1ABC on 14075210 Hz, which must be fetched at least
/// once.
async fn cqdx_server() -> MockServer {
    let server = MockServer::start().await;
    mount(
        &server,
        "/api/v1/entities",
        serde_json::json!({"entities": []}),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities/needed",
        serde_json::json!({"needed": []}),
    )
    .await;
    mount(
        &server,
        "/api/v1/entities/needed-grids",
        serde_json::json!({"grids": []}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/spots"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "groups": [{
                "dxCall": "ZL1ABC",
                "band": "20m",
                "mode": "FT8",
                "dxDxcc": 170,
                "dxEntityName": "New Zealand",
                "dxContinent": "OC",
                "dxCqZone": 32,
                "dxGrid": "RF72",
                "rarityRank": 40,
                "rarityTier": "rare",
                "frequency": 14075210,
                "bestSnr": -5,
                "reporterCount": 4,
                "sources": ["pskreporter"],
                "firstSeen": 1743689040,
                "lastSeen": 1743689040,
                "confidence": 0.9,
                "isNotable": false,
                "notableType": null
            }]
        })))
        .expect(1..)
        .mount(&server)
        .await;
    server
}

/// A headless test coordinator, rooted at `home`, with cqdx.io pointed at
/// `server`.
async fn coordinator_for(server: &MockServer, home: &std::path::Path) -> ApplicationCoordinator {
    let mut config = Config::default();
    config.network.cqdx.enabled = true;
    config.network.cqdx.base_url = server.uri();
    config.network.cqdx.token = Some(TOKEN.to_string());
    super::tests::build_coordinator_with_home(config, Some(home.to_path_buf())).await
}

/// Wait (at most [`WAIT`]) until the poller has scored ZL1ABC with its cqdx
/// rank and the bridge cache holds the group. `rarity` returns 0.5 for a
/// call it has never seen, so the wait is for the exact ranked value.
async fn wait_for_scored_spot(coordinator: &ApplicationCoordinator) {
    let want = pancetta_cqdx::rank_to_rarity(Some(40));
    assert_ne!(
        want, 0.5,
        "rank 40 must differ from the unknown-call default"
    );
    let bridge = coordinator
        .cqdx_bridge
        .as_ref()
        .expect("cqdx enabled with a token registers the bridge")
        .clone();
    let deadline = Instant::now() + WAIT;
    loop {
        let rarity = coordinator.cached_lookup.rarity("ZL1ABC");
        let cached = bridge
            .cache()
            .read()
            .await
            .spotted_callsigns()
            .contains("ZL1ABC");
        if rarity == want && cached {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "spot poll did not update rarity/cache within {WAIT:?}: rarity(ZL1ABC) = {rarity}, cached = {cached}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn one_spot_poll_reaches_the_tui_channel_the_coordinator_opened() {
    let server = cqdx_server().await;
    let home = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_for(&server, home.path()).await;

    let (_tx, rx) = coordinator.open_tui_message_channel();
    coordinator.start_cqdx_component().await;

    // `#[tokio::test]` is current-thread: a blocking `recv_timeout` would
    // starve the spawned poller, so poll with `try_recv` and yield.
    let deadline = Instant::now() + WAIT;
    let spots = loop {
        match rx.try_recv() {
            Ok(TuiMessage::SpotGroupUpdate { spots }) => break spots,
            Ok(_) => continue,
            Err(e) => {
                assert!(
                    Instant::now() < deadline,
                    "no SpotGroupUpdate within 10 s: {e:?}"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    };
    coordinator.shutdown_signal.store(true, Ordering::Release);

    assert_eq!(spots.len(), 1, "one spot group: {spots:?}");
    assert_eq!(spots[0].dx_call, "ZL1ABC");
    assert_eq!(spots[0].frequency_hz, 14_075_210);
}

#[tokio::test]
async fn a_headless_spot_poll_updates_rarity_with_no_tui() {
    let server = cqdx_server().await;
    let home = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_for(&server, home.path()).await;

    assert!(
        coordinator.tui_msg_tx.is_none(),
        "a headless coordinator opens no TUI channel"
    );
    coordinator.start_cqdx_component().await;

    wait_for_scored_spot(&coordinator).await;
    coordinator.shutdown_signal.store(true, Ordering::Release);
    server.verify().await;
}

#[tokio::test]
async fn a_spot_poll_after_the_tui_exits_still_updates_rarity() {
    let server = cqdx_server().await;
    let home = tempfile::tempdir().unwrap();
    let mut coordinator = coordinator_for(&server, home.path()).await;

    let (_tx, rx) = coordinator.open_tui_message_channel();
    drop(rx);
    coordinator.start_cqdx_component().await;

    wait_for_scored_spot(&coordinator).await;
    coordinator.shutdown_signal.store(true, Ordering::Release);
    server.verify().await;
}

#[tokio::test]
async fn open_tui_message_channel_keeps_a_sender_for_the_same_channel() {
    let home = tempfile::tempdir().unwrap();
    let mut coordinator = super::tests::build_coordinator_with_home(
        Config::default(),
        Some(home.path().to_path_buf()),
    )
    .await;

    assert!(coordinator.tui_msg_tx.is_none());
    let (_tx, rx) = coordinator.open_tui_message_channel();
    assert!(coordinator.tui_msg_tx.is_some());

    coordinator
        .tui_msg_tx
        .as_ref()
        .unwrap()
        .send(TuiMessage::FoxModeUpdate { on: true })
        .unwrap();
    assert!(matches!(
        rx.try_recv(),
        Ok(TuiMessage::FoxModeUpdate { on: true })
    ));
}
