// PAN-564: station health alerts run in the Autonomous task, so they work
// under `--headless`, where no TUI consumes the readiness snapshot.
use super::fq_f9_placement_feed_when_disabled_tests::build_coordinator;
use crate::coordinator::alerts::health::HealthCondition;
use std::sync::atomic::Ordering;
use std::time::Duration;
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};

async fn ntfy_server() -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200))
        .mount(&server)
        .await;
    server
}

/// Polls the mock every 100 ms until it holds `want` requests or `deadline`
/// passes, and returns how many it holds.
async fn wait_for_requests(server: &MockServer, want: usize, deadline: Duration) -> usize {
    let until = tokio::time::Instant::now() + deadline;
    loop {
        let n = server.received_requests().await.unwrap().len();
        if n >= want || tokio::time::Instant::now() >= until {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
async fn headless_station_posts_the_ptt_alert_from_the_autonomous_task() {
    let server = ntfy_server().await;
    let mut c = build_coordinator(false, true).await;
    {
        let mut config = c.config.write().await;
        config.alerts.ntfy.enabled = true;
        config.alerts.ntfy.server = server.uri();
        config.alerts.ntfy.topic = "shack".into();
        config.alerts.ntfy.on_health = true;
    }
    c.ptt_off_unconfirmed.store(true, Ordering::Release);
    c.start_autonomous_component()
        .await
        .expect("the Autonomous task starts headless");
    let n = wait_for_requests(&server, 1, Duration::from_secs(3)).await;
    assert_eq!(n, 1, "one PTT alert within 3 s");
    tokio::time::sleep(Duration::from_secs(1)).await;
    let requests = server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1, "no repeat while the alert is open");
    let body: serde_json::Value = requests[0].body_json().unwrap();
    assert_eq!(body["title"], "Station alert: PTT may still be keyed");
    assert_eq!(body["topic"], "shack");
    assert!(c
        .health_watch
        .lock()
        .unwrap()
        .is_open(HealthCondition::PttOffUnconfirmed));
    c.shutdown_signal.store(true, Ordering::Release);
}

#[tokio::test]
async fn headless_station_without_on_health_posts_nothing() {
    let server = ntfy_server().await;
    let mut c = build_coordinator(false, true).await;
    {
        let mut config = c.config.write().await;
        config.alerts.ntfy.enabled = true;
        config.alerts.ntfy.server = server.uri();
        config.alerts.ntfy.topic = "shack".into();
        config.alerts.ntfy.on_health = false;
    }
    c.ptt_off_unconfirmed.store(true, Ordering::Release);
    c.start_autonomous_component()
        .await
        .expect("the Autonomous task starts headless");
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(!c
        .health_watch
        .lock()
        .unwrap()
        .is_open(HealthCondition::PttOffUnconfirmed));
    c.shutdown_signal.store(true, Ordering::Release);
}
