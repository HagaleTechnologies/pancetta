// PAN-564: the health inputs map to Fault, Healthy or Unknown, agree with
// the TUI readiness strip, and alerting never changes a transmit mute.
use super::*;
use crate::coordinator::readiness::ReadinessSources;
use crate::coordinator::ApplicationCoordinator;
use pancetta_tui::readiness::ReadinessKey;
use std::time::Duration;
use HealthObs::*;

async fn coordinator(no_audio: bool) -> (tempfile::TempDir, ApplicationCoordinator) {
    let scratch = tempfile::tempdir().unwrap();
    let c = ApplicationCoordinator::new(
        pancetta_config::Config::default(),
        None,
        no_audio,
        true, // headless
        None,
        None,
        None,
        1500.0,
        Arc::new(AtomicBool::new(false)),
        Vec::new(),
        scratch.path().join("pancetta.toml"),
        true,
        None,
    )
    .await
    .unwrap();
    (scratch, c)
}

/// One faulted-or-healthy setting of all five inputs.
#[derive(Clone, Copy)]
struct Inputs {
    rig: bool,
    rx: bool,
    tx: bool,
    clock: bool,
    ptt: bool,
}

fn set(c: &ApplicationCoordinator, faults: Inputs) {
    let rig = if faults.rig {
        RigConnState::PollingFailed
    } else {
        RigConnState::Connected
    };
    c.rig_conn_state.store(rig.as_u8(), Ordering::Release);
    c.health_audio_alive.store(!faults.rx, Ordering::Release);
    c.audio_output_alive.store(!faults.tx, Ordering::Release);
    if faults.clock {
        c.clock_skew.set_warning(Some(0.8));
        c.clock_skew.set_status(ClockStatus::Skewed);
    } else {
        c.clock_skew.set_warning(None);
        c.clock_skew.set_status(ClockStatus::InSpec);
    }
    c.ptt_off_unconfirmed.store(faults.ptt, Ordering::Release);
}

#[tokio::test]
async fn each_input_maps_to_fault_healthy_or_unknown() {
    let (_scratch, c) = coordinator(false).await;
    let sources = HealthSources::from_coordinator(&c);
    for (state, want) in [
        (RigConnState::PollingFailed, Fault),
        (RigConnState::Connected, Healthy),
        (RigConnState::NotConnected, Unknown),
    ] {
        c.rig_conn_state.store(state.as_u8(), Ordering::Release);
        assert_eq!(sources.read()[0], want, "{state:?}");
    }
    for (alive, want) in [(false, Fault), (true, Healthy)] {
        c.health_audio_alive.store(alive, Ordering::Release);
        assert_eq!(sources.read()[1], want);
        c.audio_output_alive.store(alive, Ordering::Release);
        assert_eq!(sources.read()[2], want);
    }
    for (status, want) in [
        (ClockStatus::Skewed, Fault),
        (ClockStatus::InSpec, Healthy),
        (ClockStatus::NotMonitored, Unknown),
        (ClockStatus::Pending, Unknown),
        (ClockStatus::Unreachable, Unknown),
        (ClockStatus::Rechecking, Unknown),
    ] {
        c.clock_skew.set_status(status);
        assert_eq!(sources.read()[3], want, "{status:?}");
    }
    for (latched, want) in [(true, Fault), (false, Healthy)] {
        c.ptt_off_unconfirmed.store(latched, Ordering::Release);
        assert_eq!(sources.read()[4], want);
    }
}

#[tokio::test]
async fn no_audio_reports_receive_audio_unknown() {
    let (_scratch, c) = coordinator(true).await;
    let sources = HealthSources::from_coordinator(&c);
    for alive in [false, true] {
        c.health_audio_alive.store(alive, Ordering::Release);
        assert_eq!(sources.read()[1], Unknown);
    }
}

#[tokio::test]
async fn faults_match_the_readiness_strip_keys() {
    let (_scratch, c) = coordinator(false).await;
    let sources = HealthSources::from_coordinator(&c);
    let readiness = ReadinessSources::from_coordinator(&c);
    let mut app = pancetta_tui::App::new(pancetta_tui::Config::default(), None)
        .await
        .unwrap();
    let keys = [
        ReadinessKey::RigLinkLost,
        ReadinessKey::RxAudioDead,
        ReadinessKey::TxAudioDead,
        ReadinessKey::ClockSkewed,
        ReadinessKey::PttOffUnconfirmed,
    ];
    for bits in 0u8..32 {
        let faults = Inputs {
            rig: bits & 1 != 0,
            rx: bits & 2 != 0,
            tx: bits & 4 != 0,
            clock: bits & 8 != 0,
            ptt: bits & 16 != 0,
        };
        set(&c, faults);
        app.station_readiness = Some(readiness.snapshot(false, false));
        app.pipeline_health = Some(pancetta_tui::app::PipelineHealth {
            audio_alive: c.health_audio_alive.load(Ordering::Acquire),
            dsp_windows: 0,
            last_rms: 0.0,
            ft8lib_available: false,
            total_decodes: 0,
            last_decode_elapsed_ms: 0,
            last_decode_budget_exhausted: false,
            tx_attempts: 0,
            tx_defers: 0,
            decode_panic_count: 0,
            wdt_panic_count: 0,
            clock_skew_warning_s: c.clock_skew.warning(),
            development_build: false,
        });
        let strip: Vec<ReadinessKey> = pancetta_tui::readiness::readiness_items(&app)
            .into_iter()
            .map(|item| item.key)
            .filter(|key| keys.contains(key))
            .collect();
        let obs = sources.read();
        for (i, key) in keys.iter().enumerate() {
            assert_eq!(
                obs[i] == Fault,
                strip.contains(key),
                "combination {bits:05b}: {key:?} obs={:?} strip={strip:?}",
                obs[i]
            );
            assert_ne!(obs[i], Unknown, "combination {bits:05b}: {key:?}");
        }
    }
}

#[tokio::test]
async fn health_alerts_never_change_a_tx_mute() {
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .respond_with(wiremock::ResponseTemplate::new(200))
        .mount(&server)
        .await;
    let (_scratch, c) = coordinator(false).await;
    let all = Inputs {
        rig: true,
        rx: true,
        tx: true,
        clock: true,
        ptt: true,
    };
    set(&c, all);
    let readiness = ReadinessSources::from_coordinator(&c);
    let before = readiness.snapshot(false, false);
    assert!(!before.tx_mute_causes.is_empty());
    let inputs_before = (
        c.rig_conn_state.load(Ordering::Acquire),
        c.health_audio_alive.load(Ordering::Acquire),
        c.audio_output_alive.load(Ordering::Acquire),
        c.clock_skew.status(),
        c.clock_skew.warning(),
        c.ptt_off_unconfirmed.load(Ordering::Acquire),
    );

    let mut config = pancetta_config::alerts::AlertsConfig::default();
    config.ntfy.enabled = true;
    config.ntfy.server = server.uri();
    config.ntfy.topic = "shack".into();
    config.ntfy.on_health = true;
    let mut d = super::super::AlertDispatcher::new(
        config,
        crate::priority_evaluator::CachedStationLookup::new(),
        Default::default(),
        false,
        "",
    )
    .unwrap();
    let sources = HealthSources::from_coordinator(&c);
    let watch = std::sync::Mutex::new(HealthWatch::new());
    let t0 = Instant::now();
    let mut tasks = vec![];
    for n in 0..=(130_000 / 250) {
        let now = t0 + Duration::from_millis(n * 250);
        tasks.extend(d.observe_health(&watch, || sources.read(), now));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 5);

    assert_eq!(readiness.snapshot(false, false), before);
    let inputs_after = (
        c.rig_conn_state.load(Ordering::Acquire),
        c.health_audio_alive.load(Ordering::Acquire),
        c.audio_output_alive.load(Ordering::Acquire),
        c.clock_skew.status(),
        c.clock_skew.warning(),
        c.ptt_off_unconfirmed.load(Ordering::Acquire),
    );
    assert_eq!(inputs_after, inputs_before);
}
