// PAN-564: the pure hold, recovery and dedupe state machine. Every time is
// `t0 + ms` of injected time; nothing sleeps.
use super::*;
use HealthCondition::*;
use HealthObs::*;
use HealthState::*;

const DEDUPE_300: Duration = Duration::from_secs(300);

/// `condition` observed as `o`, every other condition Healthy.
fn obs(condition: HealthCondition, o: HealthObs) -> [HealthObs; 5] {
    let mut all = [Healthy; 5];
    all[condition as usize] = o;
    all
}

/// Calls `observe` every 250 ms from 0 to `end_ms` inclusive and collects
/// `(ms, event)` for every admitted event.
fn run(
    watch: &mut HealthWatch,
    t0: Instant,
    end_ms: u64,
    dedupe: Duration,
    f: impl Fn(u64) -> [HealthObs; 5],
    mut admit: impl FnMut(u64, &HealthEvent) -> bool,
) -> Vec<(u64, HealthEvent)> {
    let mut out = vec![];
    let mut ms = 0;
    while ms <= end_ms {
        let now = t0 + Duration::from_millis(ms);
        for event in watch.observe(now, f(ms), dedupe, &mut |e| admit(ms, e)) {
            out.push((ms, event));
        }
        ms += 250;
    }
    out
}

fn ev(condition: HealthCondition, state: HealthState, down_secs: u64) -> HealthEvent {
    HealthEvent {
        condition,
        state,
        down_secs,
        began_secs_ago: None,
    }
}

/// A lost event sent after its fault had already cleared: `down_secs` is how
/// long the fault lasted and `began` the seconds since it began.
fn late_lost(condition: HealthCondition, down_secs: u64, began: u64) -> HealthEvent {
    HealthEvent {
        condition,
        state: Lost,
        down_secs,
        began_secs_ago: Some(began),
    }
}

#[test]
fn receive_audio_dead_for_60_s_raises_one_lost_event() {
    let mut w = HealthWatch::new();
    let got = run(
        &mut w,
        Instant::now(),
        600_000,
        DEDUPE_300,
        |_| obs(RxAudioDead, Fault),
        |_, _| true,
    );
    assert_eq!(got, vec![(60_000, ev(RxAudioDead, Lost, 60))]);
    assert!(w.is_open(RxAudioDead));
}

#[test]
fn rig_link_lost_for_5_s_raises_nothing() {
    let mut w = HealthWatch::new();
    let mut asked = 0;
    let got = run(
        &mut w,
        Instant::now(),
        600_000,
        DEDUPE_300,
        |ms| obs(RigLinkLost, if ms < 5_000 { Fault } else { Healthy }),
        |_, _| {
            asked += 1;
            true
        },
    );
    assert!(got.is_empty());
    assert_eq!(asked, 0, "the dispatcher must never be asked to admit");
    assert!(!w.is_open(RigLinkLost));
}

#[test]
fn recovery_is_raised_once_after_60_s_healthy() {
    let mut w = HealthWatch::new();
    let got = run(
        &mut w,
        Instant::now(),
        900_000,
        DEDUPE_300,
        |ms| obs(RxAudioDead, if ms < 100_000 { Fault } else { Healthy }),
        |_, _| true,
    );
    assert_eq!(
        got,
        vec![
            (60_000, ev(RxAudioDead, Lost, 60)),
            (160_000, ev(RxAudioDead, Recovered, 100)),
        ]
    );
    assert!(!w.is_open(RxAudioDead));
}

#[test]
fn flapping_fault_waits_for_dedupe_secs() {
    let flap = |ms: u64| {
        obs(
            RigLinkLost,
            if (180_000..250_000).contains(&ms) {
                Healthy
            } else {
                Fault
            },
        )
    };
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        1_000_000,
        DEDUPE_300,
        flap,
        |_, _| true,
    );
    assert_eq!(
        got,
        vec![
            (60_000, ev(RigLinkLost, Lost, 60)),
            (240_000, ev(RigLinkLost, Recovered, 180)),
            (360_000, ev(RigLinkLost, Lost, 110)),
        ]
    );
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        1_000_000,
        Duration::from_secs(600),
        flap,
        |_, _| true,
    );
    assert_eq!(
        got,
        vec![
            (60_000, ev(RigLinkLost, Lost, 60)),
            (240_000, ev(RigLinkLost, Recovered, 180)),
            (660_000, ev(RigLinkLost, Lost, 410)),
        ]
    );
    // A quick flap: healthy for under the recovery hold, so the alert stays
    // open and nothing more is sent.
    let mut w = HealthWatch::new();
    let got = run(
        &mut w,
        Instant::now(),
        1_000_000,
        DEDUPE_300,
        |ms| {
            obs(
                RigLinkLost,
                if (180_000..185_000).contains(&ms) {
                    Healthy
                } else {
                    Fault
                },
            )
        },
        |_, _| true,
    );
    assert_eq!(got, vec![(60_000, ev(RigLinkLost, Lost, 60))]);
    assert!(w.is_open(RigLinkLost));
}

#[test]
fn ptt_off_unconfirmed_is_raised_on_the_first_tick() {
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        600_000,
        DEDUPE_300,
        |ms| obs(PttOffUnconfirmed, if ms < 1_000 { Fault } else { Healthy }),
        |_, _| true,
    );
    assert_eq!(
        got,
        vec![
            (0, ev(PttOffUnconfirmed, Lost, 0)),
            (61_000, ev(PttOffUnconfirmed, Recovered, 1)),
        ]
    );
}

#[test]
fn refused_admission_defers_and_never_drops() {
    let mut refused_at = vec![];
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        600_000,
        DEDUPE_300,
        |_| obs(RxAudioDead, Fault),
        |ms, _| {
            let ok = ms >= 200_000;
            if !ok {
                refused_at.push(ms);
            }
            ok
        },
    );
    assert_eq!(got, vec![(200_000, ev(RxAudioDead, Lost, 200))]);
    assert_eq!(refused_at.first(), Some(&60_000));
}

#[test]
fn refused_due_alert_survives_the_fault_clearing() {
    // Receive audio dead from 0 to 150 s, every target refusing until 300 s:
    // the lost alert was due at 60 s, so it is sent once a target is free,
    // and its recovery (healthy since 150 s) follows 60 s after that send.
    // The late lost alert reports how long the fault lasted (150 s, the same
    // value its recovery reports), while `began_secs_ago` keeps when it
    // began.
    let mut refused = 0;
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        900_000,
        DEDUPE_300,
        |ms| obs(RxAudioDead, if ms < 150_000 { Fault } else { Healthy }),
        |ms, _| {
            let ok = ms >= 300_000;
            if !ok {
                refused += 1;
            }
            ok
        },
    );
    assert_eq!(
        got,
        vec![
            (300_000, late_lost(RxAudioDead, 150, 300)),
            (360_000, ev(RxAudioDead, Recovered, 150)),
        ]
    );
    assert!(refused > 0);
    // Unknown after the fault clears keeps the due alert but holds back its
    // recovery until health is seen again for 60 s.
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        900_000,
        DEDUPE_300,
        |ms| {
            obs(
                RxAudioDead,
                match ms {
                    0..150_000 => Fault,
                    150_000..400_000 => Unknown,
                    _ => Healthy,
                },
            )
        },
        |ms, _| ms >= 300_000,
    );
    assert_eq!(
        got,
        vec![
            (300_000, ev(RxAudioDead, Lost, 300)),
            (460_000, ev(RxAudioDead, Recovered, 400)),
        ]
    );
}

/// PAN-605: an unconfirmed PTT off from 0 to 20 s, every target refusing
/// until 200 s. The lost alert sent at 200 s reports how long the fault
/// lasted (20 s, the same value its recovery reports), while its message
/// still says when the fault began and the payload keeps the 20 s.
#[test]
fn late_lost_alert_reports_how_long_the_fault_lasted() {
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        600_000,
        DEDUPE_300,
        |ms| obs(PttOffUnconfirmed, if ms < 20_000 { Fault } else { Healthy }),
        |ms, _| ms >= 200_000,
    );
    assert_eq!(
        got,
        vec![
            (200_000, late_lost(PttOffUnconfirmed, 20, 200)),
            (260_000, ev(PttOffUnconfirmed, Recovered, 20)),
        ]
    );
    let lost = &got[0].1;
    assert_eq!(
        lost.message(),
        "The rig did not confirm PTT off. Check the radio now; it may still be transmitting. It began 3 minutes ago."
    );
    let payload = lost.webhook_payload(UtcTimestamp::now());
    assert_eq!(payload["down_secs"], 20);
}

#[test]
fn unknown_observations_open_and_close_nothing() {
    // Receive audio Unknown (as under --no-audio) never opens an alert.
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        600_000,
        DEDUPE_300,
        |_| obs(RxAudioDead, Unknown),
        |_, _| true,
    );
    assert!(got.is_empty());
    // A clock step reads Rechecking (Unknown): no false recovery.
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        2_100_000,
        DEDUPE_300,
        |ms| {
            obs(
                ClockSkewed,
                match ms {
                    0..100_000 => Fault,
                    100_000..1_900_000 => Unknown,
                    _ => Healthy,
                },
            )
        },
        |_, _| true,
    );
    assert_eq!(
        got,
        vec![
            (60_000, ev(ClockSkewed, Lost, 60)),
            (1_960_000, ev(ClockSkewed, Recovered, 1900)),
        ]
    );
    // A pending rig fault that turns Unknown is cancelled.
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        600_000,
        DEDUPE_300,
        |ms| obs(RigLinkLost, if ms < 30_000 { Fault } else { Unknown }),
        |_, _| true,
    );
    assert!(got.is_empty());
}

#[test]
fn two_conditions_raise_independently() {
    let got = run(
        &mut HealthWatch::new(),
        Instant::now(),
        120_000,
        DEDUPE_300,
        |_| [Fault, Healthy, Fault, Healthy, Healthy],
        |_, _| true,
    );
    assert_eq!(
        got,
        vec![
            (60_000, ev(RigLinkLost, Lost, 60)),
            (60_000, ev(TxAudioDead, Lost, 60)),
        ]
    );
}
