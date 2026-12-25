// PAN-564: station health alerts through the dispatcher. Every time is
// `t0 + ms` of injected time; nothing sleeps.
use super::health::{HealthCondition, HealthObs, HealthWatch};
use super::*;
use wiremock::{matchers::method, Mock, MockServer, ResponseTemplate};
use HealthObs::*;

async fn server_answering(status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(status))
        .mount(&server)
        .await;
    server
}

fn ntfy_config(config: &mut AlertsConfig, server: &MockServer) {
    config.ntfy.enabled = true;
    config.ntfy.server = server.uri();
    config.ntfy.topic = "shack".into();
    config.ntfy.on_health = true;
}

fn webhook_config(config: &mut AlertsConfig, server: &MockServer) {
    config.webhook.enabled = true;
    config.webhook.url = format!("{}/hook", server.uri());
    config.webhook.allow_private_targets = true;
    config.webhook.on_health = true;
}

fn dispatcher(config: AlertsConfig) -> AlertDispatcher {
    AlertDispatcher::new(
        config,
        CachedStationLookup::new(),
        Default::default(),
        false,
        "",
    )
    .unwrap()
}

/// `condition` observed as `o`, every other condition Healthy.
fn obs(condition: HealthCondition, o: HealthObs) -> [HealthObs; 5] {
    let mut all = [Healthy; 5];
    all[condition as usize] = o;
    all
}

/// Calls `observe_health` every 250 ms from `from_ms` to `to_ms` inclusive.
fn drive(
    d: &mut AlertDispatcher,
    watch: &Mutex<HealthWatch>,
    t0: Instant,
    from_ms: u64,
    to_ms: u64,
    f: impl Fn(u64) -> [HealthObs; 5],
) -> Vec<tokio::task::JoinHandle<()>> {
    let mut tasks = vec![];
    let mut ms = from_ms;
    while ms <= to_ms {
        tasks.extend(d.observe_health(watch, || f(ms), t0 + Duration::from_millis(ms)));
        ms += 250;
    }
    tasks
}

async fn complete(tasks: Vec<tokio::task::JoinHandle<()>>) {
    for task in tasks {
        task.await.unwrap();
    }
}

async fn bodies(server: &MockServer) -> Vec<(String, Value)> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|r| (r.url.path().to_string(), r.body_json().unwrap()))
        .collect()
}

#[tokio::test]
async fn rx_audio_dead_for_60_s_sends_one_ntfy_alert() {
    let server = server_answering(200).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &server);
    let mut d = dispatcher(config);
    let watch = Mutex::new(HealthWatch::new());
    let t0 = Instant::now();
    let dead = |_| obs(HealthCondition::RxAudioDead, Fault);
    complete(drive(&mut d, &watch, t0, 0, 59_750, dead)).await;
    assert!(bodies(&server).await.is_empty());
    complete(drive(&mut d, &watch, t0, 60_000, 60_000, dead)).await;
    let got = bodies(&server).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "/");
    assert_eq!(got[0].1["topic"], "shack");
    assert_eq!(got[0].1["title"], "Station alert: receive audio is dead");
    assert_eq!(
        got[0].1["message"],
        "No audio is arriving from the input device, so nothing is being decoded. It began 1 minute ago."
    );
    complete(drive(&mut d, &watch, t0, 60_250, 600_000, dead)).await;
    assert_eq!(bodies(&server).await.len(), 1);
}

#[tokio::test]
async fn rig_glitch_of_5_s_sends_nothing() {
    let ntfy = server_answering(200).await;
    let hook = server_answering(204).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &ntfy);
    webhook_config(&mut config, &hook);
    let mut d = dispatcher(config);
    let watch = Mutex::new(HealthWatch::new());
    complete(drive(&mut d, &watch, Instant::now(), 0, 600_000, |ms| {
        obs(
            HealthCondition::RigLinkLost,
            if ms < 5_000 { Fault } else { Healthy },
        )
    }))
    .await;
    assert!(bodies(&ntfy).await.is_empty());
    assert!(bodies(&hook).await.is_empty());
}

#[tokio::test]
async fn recovery_message_is_sent_once() {
    let server = server_answering(200).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &server);
    let mut d = dispatcher(config);
    let watch = Mutex::new(HealthWatch::new());
    let t0 = Instant::now();
    let f = |ms| {
        obs(
            HealthCondition::RxAudioDead,
            if ms < 100_000 { Fault } else { Healthy },
        )
    };
    complete(drive(&mut d, &watch, t0, 0, 159_750, f)).await;
    assert_eq!(bodies(&server).await.len(), 1);
    complete(drive(&mut d, &watch, t0, 160_000, 160_000, f)).await;
    let got = bodies(&server).await;
    assert_eq!(got.len(), 2);
    assert_eq!(
        got[1].1["title"],
        "Station recovered: receive audio is working"
    );
    assert_eq!(
        got[1].1["message"],
        "Audio is arriving from the input device again. It lasted 1 minute."
    );
    complete(drive(&mut d, &watch, t0, 160_250, 900_000, f)).await;
    assert_eq!(bodies(&server).await.len(), 2);
}

#[tokio::test]
async fn flapping_rig_link_sends_no_repeat_inside_dedupe_secs() {
    let server = server_answering(200).await;
    let mut config = AlertsConfig {
        dedupe_secs: 300,
        ..Default::default()
    };
    ntfy_config(&mut config, &server);
    let mut d = dispatcher(config);
    let watch = Mutex::new(HealthWatch::new());
    let t0 = Instant::now();
    let f = |ms: u64| {
        obs(
            HealthCondition::RigLinkLost,
            if (180_000..250_000).contains(&ms) {
                Healthy
            } else {
                Fault
            },
        )
    };
    complete(drive(&mut d, &watch, t0, 0, 359_750, f)).await;
    let got = bodies(&server).await;
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].1["title"], "Station alert: rig link lost");
    assert_eq!(got[1].1["title"], "Station recovered: rig link is back");
    complete(drive(&mut d, &watch, t0, 360_000, 360_000, f)).await;
    let got = bodies(&server).await;
    assert_eq!(got.len(), 3);
    assert_eq!(got[2].1["title"], "Station alert: rig link lost");
}

#[tokio::test]
async fn ptt_off_unconfirmed_posts_on_the_first_observation() {
    let server = server_answering(200).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &server);
    let mut d = dispatcher(config);
    let watch = Mutex::new(HealthWatch::new());
    complete(d.observe_health(
        &watch,
        || obs(HealthCondition::PttOffUnconfirmed, Fault),
        Instant::now(),
    ))
    .await;
    let got = bodies(&server).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].1["title"], "Station alert: PTT may still be keyed");
}

#[tokio::test]
async fn paused_target_defers_a_health_alert() {
    let server = server_answering(200).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &server);
    let mut d = dispatcher(config);
    let t0 = Instant::now();
    d.delivery[0].lock().unwrap().paused_until = Some(t0 + Duration::from_secs(200));
    let watch = Mutex::new(HealthWatch::new());
    let dead = |_| obs(HealthCondition::RxAudioDead, Fault);
    complete(drive(&mut d, &watch, t0, 0, 199_750, dead)).await;
    assert!(bodies(&server).await.is_empty());
    complete(drive(&mut d, &watch, t0, 200_000, 200_000, dead)).await;
    let got = bodies(&server).await;
    assert_eq!(got.len(), 1);
    assert!(got[0].1["message"]
        .as_str()
        .unwrap()
        .ends_with("It began 3 minutes ago."));
}

#[tokio::test]
async fn one_available_target_admits_the_event() {
    let ntfy = server_answering(200).await;
    let hook = server_answering(204).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &ntfy);
    webhook_config(&mut config, &hook);
    let mut d = dispatcher(config);
    let t0 = Instant::now();
    d.delivery[0].lock().unwrap().paused_until = Some(t0 + Duration::from_secs(200));
    let watch = Mutex::new(HealthWatch::new());
    let dead = |_| obs(HealthCondition::RxAudioDead, Fault);
    complete(drive(&mut d, &watch, t0, 0, 59_750, dead)).await;
    assert!(bodies(&hook).await.is_empty());
    complete(drive(&mut d, &watch, t0, 60_000, 60_000, dead)).await;
    let got = bodies(&hook).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "/hook");
    assert_eq!(got[0].1["type"], "health_alert");
    assert_eq!(got[0].1["condition"], "rx_audio_dead");
    assert_eq!(got[0].1["state"], "lost");
    // The event was admitted, so ntfy never gets it when its pause ends.
    complete(drive(&mut d, &watch, t0, 60_250, 300_000, dead)).await;
    assert!(bodies(&ntfy).await.is_empty());
    assert_eq!(bodies(&hook).await.len(), 1);
}

/// Every condition faulted for ten minutes.
fn all_fault(_: u64) -> [HealthObs; 5] {
    [Fault; 5]
}

#[tokio::test]
async fn replay_sends_no_health_alert() {
    let ntfy = server_answering(200).await;
    let hook = server_answering(204).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &ntfy);
    webhook_config(&mut config, &hook);
    let mut d = dispatcher(crate::coordinator::autonomous::alert_delivery_config(
        config, true,
    ));
    assert!(!d.health_enabled());
    let watch = Mutex::new(HealthWatch::new());
    complete(drive(&mut d, &watch, Instant::now(), 0, 600_000, all_fault)).await;
    assert!(bodies(&ntfy).await.is_empty());
    assert!(bodies(&hook).await.is_empty());
}

#[tokio::test]
async fn pre_change_alerts_config_sends_no_health_alert() {
    let ntfy = server_answering(200).await;
    let hook = server_answering(204).await;
    let cfg: pancetta_config::Config = toml::from_str(
        r#"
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
"#,
    )
    .unwrap();
    let mut config = cfg.alerts;
    config.ntfy.server = ntfy.uri();
    config.webhook.url = format!("{}/hook", hook.uri());
    config.webhook.allow_private_targets = true;
    let mut d = dispatcher(config);
    assert!(!d.health_enabled());
    let watch = Mutex::new(HealthWatch::new());
    complete(drive(&mut d, &watch, Instant::now(), 0, 600_000, all_fault)).await;
    assert!(bodies(&ntfy).await.is_empty());
    assert!(bodies(&hook).await.is_empty());
}

#[tokio::test]
async fn each_target_on_health_is_independent() {
    let dead = |_| obs(HealthCondition::RxAudioDead, Fault);
    for ntfy_on in [true, false] {
        let ntfy = server_answering(200).await;
        let hook = server_answering(204).await;
        let mut config = AlertsConfig::default();
        config.bell.enabled = true;
        ntfy_config(&mut config, &ntfy);
        webhook_config(&mut config, &hook);
        config.ntfy.on_health = ntfy_on;
        config.webhook.on_health = !ntfy_on;
        let mut d = AlertDispatcher::new(
            config,
            CachedStationLookup::new(),
            Default::default(),
            true,
            "",
        )
        .unwrap();
        assert!(d.health_enabled());
        let watch = Mutex::new(HealthWatch::new());
        let t0 = Instant::now();
        // The bell is enabled but never rung: `on_health` admits through
        // ntfy or the webhook only, and returns no bell flag.
        complete(drive(&mut d, &watch, t0, 0, 60_000, dead)).await;
        let (n, h) = (bodies(&ntfy).await, bodies(&hook).await);
        if ntfy_on {
            assert_eq!(n.len(), 1);
            assert_eq!(n[0].0, "/");
            assert!(h.is_empty());
        } else {
            assert!(n.is_empty());
            assert_eq!(h.len(), 1);
            assert_eq!(h[0].0, "/hook");
            assert_eq!(h[0].1["type"], "health_alert");
        }
    }
    let ntfy = server_answering(200).await;
    let hook = server_answering(204).await;
    let mut config = AlertsConfig::default();
    ntfy_config(&mut config, &ntfy);
    webhook_config(&mut config, &hook);
    config.ntfy.enabled = false;
    config.webhook.enabled = false;
    let mut d = dispatcher(config);
    assert!(!d.health_enabled());
    let watch = Mutex::new(HealthWatch::new());
    complete(drive(&mut d, &watch, Instant::now(), 0, 600_000, all_fault)).await;
    assert!(bodies(&ntfy).await.is_empty());
    assert!(bodies(&hook).await.is_empty());
}

#[derive(Clone)]
struct Log(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn health_alert_logs_one_info_line_per_alert() {
    // Exact log counts need process isolation: parallel scoped subscribers
    // share tracing's callsite interest cache and can miss an event.
    if std::env::var_os("PAN564_HEALTH_LOG_CHILD").is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "coordinator::alerts::health_alert_tests::health_alert_logs_one_info_line_per_alert",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("PAN564_HEALTH_LOG_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let log = Log(Arc::default());
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let server = server_answering(200).await;
        let mut config = AlertsConfig::default();
        ntfy_config(&mut config, &server);
        let mut d = dispatcher(config);
        let watch = Mutex::new(HealthWatch::new());
        let f = |ms| {
            obs(
                HealthCondition::RxAudioDead,
                if ms < 100_000 { Fault } else { Healthy },
            )
        };
        complete(drive(&mut d, &watch, Instant::now(), 0, 300_000, f)).await;
        assert_eq!(bodies(&server).await.len(), 2);
    });
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("health alert"))
        .collect();
    assert_eq!(lines.len(), 2, "{text}");
    for (line, state) in lines.iter().zip(["lost", "recovered"]) {
        assert!(line.contains("INFO"), "{line}");
        assert!(line.contains("pancetta::alerts"), "{line}");
        assert!(line.contains("condition=rx_audio_dead"), "{line}");
        assert!(line.contains(&format!("state={state}")), "{line}");
    }
    assert_eq!(text.matches("decode alert").count(), 0, "{text}");
}
